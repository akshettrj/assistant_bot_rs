//! The Zomato provider, through the web app (`zomato.com`), replaying the
//! owner's browser session ([`WebClient`]): the cookie (`zat` is the login)
//! and the CSRF token, which the web app sends back as `x-zomato-csrft`.
//! See `docs/plans/deliveries.md`.
//!
//! - order list: `GET /webroutes/user/orders?page=1` →
//!   [`parse::active_orders`], and how a finished order ended;
//! - one order: `POST /webroutes/postOrder/pollCrystalData` with the form
//!   `hashIds=<code>` → [`parse::track`]. An order is named by its 8-letter
//!   code (`hashId`), the one in its tracking page's URL.

pub mod parse;

use futures::future::BoxFuture;
use serde_json::Value;
use url::Url;

use super::{
    links,
    model::{OrderRef, OrderSnapshot},
    provider::{Account, FetchError, Fetched, Provider},
    session::WebSession,
    settings::ZomatoConfig,
    web::WebClient,
};
use crate::config::Secret;

const ZOMATO_WEB: &str = "https://www.zomato.com";
const ORDER_LIST: &str = "/webroutes/user/orders";
const TRACK_ORDER: &str = "/webroutes/postOrder/pollCrystalData";
/// The login cookie.
const LOGIN_COOKIE: &str = "zat";
/// The CSRF cookie, echoed in [`CSRF_HEADER`].
const CSRF_COOKIE: &str = "csrf";
const CSRF_HEADER: &str = "x-zomato-csrft";

/// The configured Zomato provider.
pub struct ZomatoProvider {
    web_base: String,
    web: WebClient,
}

impl ZomatoProvider {
    pub fn new(config: &ZomatoConfig) -> Self {
        Self {
            web_base: config
                .web_base
                .as_deref()
                .unwrap_or(ZOMATO_WEB)
                .trim_end_matches('/')
                .to_string(),
            web: WebClient::new(links::ZOMATO, "Zomato"),
        }
    }

    fn session<'a>(&self, account: &'a Account) -> Result<&'a WebSession, FetchError> {
        account
            .session
            .as_ref()
            .ok_or_else(|| self.web.needs_login())
    }

    /// The first page of the order list (the newest orders).
    async fn order_list(&self, account: &Account) -> Result<Fetched<Value>, FetchError> {
        let request = self
            .web
            .get(&format!("{}{ORDER_LIST}", self.web_base))
            .query(&[("page", "1")]);
        let page = self
            .web
            .send_json(request, self.session(account)?, &[])
            .await?;
        if !parse::is_order_list(&page.value) {
            return Err(self.web.needs_login());
        }
        Ok(page)
    }

    async fn discover_inner(
        &self,
        account: &Account,
    ) -> Result<Fetched<Vec<OrderRef>>, FetchError> {
        let page = self.order_list(account).await?;
        Ok(Fetched::new(
            parse::active_orders(&page.value),
            page.session,
        ))
    }

    async fn fetch_inner(
        &self,
        order: &OrderRef,
        account: &Account,
    ) -> Result<Fetched<OrderSnapshot>, FetchError> {
        if order.is_unresolved() {
            return Err(FetchError::Other(
                "this link has to be matched to an order first".to_string(),
            ));
        }
        let request = self
            .web
            .post(&format!("{}{TRACK_ORDER}", self.web_base))
            .form(&[("hashIds", order.id.as_str())]);
        let page = self
            .web
            .send_json(request, self.session(account)?, &[])
            .await?;
        if let Some(snapshot) = parse::track(&page.value) {
            return Ok(Fetched::new(snapshot, page.session));
        }

        // No tracking any more: the order list says how it ended.
        let mut account = account.clone();
        if let Some(session) = page.session {
            account.session = Some(session);
        }
        let list = self.order_list(&account).await?;
        let session = list.session.or(account.session);
        match parse::final_status(&list.value, &order.id) {
            Some(snapshot) => Ok(Fetched::new(snapshot, session)),
            None => Err(FetchError::Other(
                "Zomato sent no tracking for this order".to_string(),
            )),
        }
    }
}

impl Provider for ZomatoProvider {
    fn id(&self) -> &'static str {
        links::ZOMATO
    }

    fn display_name(&self) -> &'static str {
        "Zomato"
    }

    fn login_help(&self) -> String {
        format!(
            "In a browser logged in to {base}, open DevTools → Network, reload any page, \
             right-click a request to {base}/webroutes/… and pick Copy → Copy as cURL (bash). \
             Then, in a private chat with me, send:\n/deliveries login zomato curl <the copied \
             command>\n(or attach it as a .txt file with that caption). The message is deleted \
             once read.",
            base = self.web_base,
        )
    }

    fn parse_link(&self, url: &Url) -> Option<OrderRef> {
        links::parse_zomato(url)
    }

    fn fetch<'a>(
        &'a self,
        order: &'a OrderRef,
        account: &'a Account,
    ) -> BoxFuture<'a, Result<Fetched<OrderSnapshot>, FetchError>> {
        Box::pin(self.fetch_inner(order, account))
    }

    fn discover<'a>(
        &'a self,
        account: &'a Account,
    ) -> BoxFuture<'a, Result<Fetched<Vec<OrderRef>>, FetchError>> {
        Box::pin(self.discover_inner(account))
    }

    fn account_from_session(&self, mut session: WebSession) -> Result<Account, String> {
        let token = session
            .cookie(LOGIN_COOKIE)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                format!(
                    "that request carries no login; copy one from {} while logged in",
                    self.web_base
                )
            })?;
        // A copied GET has no CSRF header; the web app echoes the cookie.
        if session.header(CSRF_HEADER).is_none()
            && let Some(csrf) = session.cookie(CSRF_COOKIE)
        {
            session.set_header(CSRF_HEADER, csrf);
        }
        let device_uuid = session.cookie("cid").unwrap_or_else(|| "web".to_string());
        Ok(Account {
            provider: links::ZOMATO.to_string(),
            access_token: Secret::new(token),
            refresh_token: None,
            device_uuid,
            session: Some(session),
            expires_at: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> ZomatoProvider {
        ZomatoProvider::new(&ZomatoConfig::default())
    }

    #[test]
    fn a_session_login_needs_the_login_cookie_and_gets_the_csrf_header() {
        let session = WebSession::from_headers([("cookie", "zat=token1; csrf=abc; cid=device1")]);
        let account = provider().account_from_session(session).unwrap();
        assert_eq!(account.access_token.expose(), "token1");
        assert_eq!(account.device_uuid, "device1");
        assert_eq!(account.session.unwrap().header(CSRF_HEADER), Some("abc"));

        let logged_out = WebSession::from_headers([("cookie", "csrf=abc")]);
        assert!(provider().account_from_session(logged_out).is_err());
    }
}
