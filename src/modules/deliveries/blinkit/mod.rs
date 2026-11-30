//! The Blinkit family provider, through the web app (`blinkit.com`). Blinkit
//! and Bistro are one app on different hosts, so one implementation serves
//! both, configured twice. See `docs/plans/deliveries.md`.
//!
//! The web API sits behind a bot wall, so the bot replays the owner's browser
//! session: every header from a pasted "Copy as cURL" (cookie, `access_token`,
//! `auth_key`, device ids), with cookies the server refreshes merged back in.
//!
//! - order list: `POST /v1/layout/order_history` → [`parse::active_orders`];
//! - one order: `POST /v1/layout/crystal_track_order?cart_id=…&order_id=…` →
//!   [`parse::track`].

pub mod parse;

use futures::future::BoxFuture;
use reqwest::{
    StatusCode,
    header::{CONTENT_TYPE, SET_COOKIE},
};
use serde_json::Value;
use url::Url;

use super::{
    links,
    model::{OrderRef, OrderSnapshot},
    provider::{Account, FetchError, Fetched, Provider},
    session::WebSession,
    settings::BlinkitConfig,
};
use crate::config::Secret;

const BLINKIT_WEB: &str = "https://blinkit.com";
/// Unverified: Bistro's web host, assumed to mirror Blinkit's.
const BISTRO_WEB: &str = "https://bistro.blinkit.com";
const ORDER_HISTORY: &str = "/v1/layout/order_history";
const TRACK_ORDER: &str = "/v1/layout/crystal_track_order";
/// The cookie the web app keeps the access token in.
const TOKEN_COOKIE: &str = "gr_1_accessToken";

/// A configured Blinkit-family provider.
pub struct BlinkitProvider {
    id: &'static str,
    display_name: &'static str,
    web_base: String,
    /// Overrides the session's `auth_key` header, when set.
    auth_key: Option<Secret<String>>,
    client: reqwest::Client,
}

impl BlinkitProvider {
    pub fn blinkit(config: &BlinkitConfig) -> Self {
        Self::build(links::BLINKIT, "Blinkit", BLINKIT_WEB, config)
    }

    pub fn bistro(config: &BlinkitConfig) -> Self {
        Self::build(links::BISTRO, "Bistro", BISTRO_WEB, config)
    }

    fn build(
        id: &'static str,
        display_name: &'static str,
        default_base: &str,
        config: &BlinkitConfig,
    ) -> Self {
        Self {
            id,
            display_name,
            web_base: config
                .web_base
                .as_deref()
                .unwrap_or(default_base)
                .trim_end_matches('/')
                .to_string(),
            auth_key: config.auth_key.clone(),
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
        }
    }

    fn needs_login(&self) -> FetchError {
        FetchError::NeedsLogin(self.id.to_string())
    }

    /// POSTs `{}` to `path` as the account's browser, returning the JSON and
    /// the session if the server refreshed its cookies.
    async fn post(
        &self,
        account: &Account,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Fetched<Value>, FetchError> {
        let session = account.session.as_ref().ok_or_else(|| self.needs_login())?;
        let mut request = self
            .client
            .post(format!("{}{path}", self.web_base))
            .query(query);
        // `header` appends, so the ones set below are skipped here.
        let overridden = |name: &str| {
            matches!(name, "access_token" | "content-type")
                || (name == "auth_key" && self.auth_key.is_some())
        };
        for (name, value) in session.headers().filter(|(name, _)| !overridden(name)) {
            request = request.header(name, value);
        }
        request = request
            .header("access_token", account.access_token.expose())
            .header("content-type", "application/json")
            .body("{}");
        if let Some(auth_key) = &self.auth_key {
            request = request.header("auth_key", auth_key.expose());
        }

        let response = request
            .send()
            .await
            .map_err(|error| FetchError::Network(error.without_url().to_string()))?;
        let status = response.status();
        let mut refreshed = session.clone();
        let changed = refreshed.merge_set_cookies(
            response
                .headers()
                .get_all(SET_COOKIE)
                .iter()
                .filter_map(|value| value.to_str().ok()),
        );
        let refreshed = changed.then_some(refreshed);

        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                // Cloudflare's bot protection answers with an HTML challenge;
                // the API's own refusals are JSON.
                let headers = response.headers();
                let blocked = headers.contains_key("cf-mitigated")
                    || headers
                        .get(CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|kind| kind.starts_with("text/html"));
                tracing::warn!(provider = self.id, %status, blocked, path, "a request was refused");
                return Err(if blocked {
                    FetchError::Blocked(format!(
                        "{}'s bot protection refused the request ({status}); this server's IP may \
                         be blocked",
                        self.display_name
                    ))
                } else {
                    self.needs_login()
                });
            }
            StatusCode::NOT_FOUND | StatusCode::GONE => return Err(FetchError::Gone),
            status if !status.is_success() => {
                return Err(FetchError::Other(format!(
                    "{} returned {status}",
                    self.display_name
                )));
            }
            _ => {}
        }
        let value = response
            .json::<Value>()
            .await
            .map_err(|error| FetchError::Other(format!("unreadable response: {error}")))?;
        Ok(Fetched::new(value, refreshed))
    }

    async fn discover_inner(
        &self,
        account: &Account,
    ) -> Result<Fetched<Vec<OrderRef>>, FetchError> {
        let page = self.post(account, ORDER_HISTORY, &[]).await?;
        Ok(Fetched::new(
            parse::active_orders(&page.value, self.id),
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
        // A link without the cart id: find it in the order list.
        let mut session = None;
        let cart_id = match order.param("cart_id") {
            Some(cart_id) => cart_id.to_string(),
            None => {
                let listed = self.discover_inner(account).await?;
                session = listed.session;
                listed
                    .value
                    .into_iter()
                    .find(|listed| listed.same_order(order))
                    .and_then(|listed| listed.param("cart_id").map(str::to_string))
                    .ok_or(FetchError::Gone)?
            }
        };

        let page = self
            .post(
                account,
                TRACK_ORDER,
                &[("cart_id", &cart_id), ("order_id", &order.id)],
            )
            .await?;
        let snapshot = parse::track(&page.value).ok_or_else(|| {
            FetchError::Other(format!("an unknown {} tracking page", self.display_name))
        })?;
        Ok(Fetched::new(snapshot, page.session.or(session)))
    }
}

impl Provider for BlinkitProvider {
    fn id(&self) -> &'static str {
        self.id
    }

    fn display_name(&self) -> &'static str {
        self.display_name
    }

    fn login_help(&self) -> String {
        format!(
            "In a browser logged in to {base}, open DevTools → Network, reload, right-click a \
             request to {base}/v1/… and pick Copy → Copy as cURL (bash). Then, in a private chat \
             with me, send:\n/deliveries login {id} curl <the copied command>\n(or attach it as a \
             .txt file with that caption). The message is deleted once read.",
            base = self.web_base,
            id = self.id,
        )
    }

    fn parse_link(&self, url: &Url) -> Option<OrderRef> {
        links::parse_blinkit_family(url).filter(|order| order.provider == self.id)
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
            .header("access_token")
            .map(str::to_string)
            .or_else(|| session.cookie(TOKEN_COOKIE))
            .filter(|token| !token.is_empty() && token != "null")
            .ok_or_else(|| {
                format!(
                    "that request carries no login; copy one from {} while logged in",
                    self.web_base
                )
            })?;
        session.set_header("access_token", token.clone());
        let device_uuid = session.header("device_id").unwrap_or("web").to_string();
        Ok(Account {
            provider: self.id.to_string(),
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

    fn provider() -> BlinkitProvider {
        BlinkitProvider::blinkit(&BlinkitConfig::default())
    }

    #[test]
    fn a_session_login_takes_the_token_from_the_header_or_cookie() {
        let from_header =
            WebSession::from_headers([("access_token", "v2::a"), ("device_id", "d1")]);
        let account = provider().account_from_session(from_header).unwrap();
        assert_eq!(account.access_token.expose(), "v2::a");
        assert_eq!(account.device_uuid, "d1");

        let from_cookie = WebSession::from_headers([("cookie", "x=1; gr_1_accessToken=v2%3A%3Ab")]);
        let account = provider().account_from_session(from_cookie).unwrap();
        assert_eq!(account.access_token.expose(), "v2::b");
        assert_eq!(
            account.session.unwrap().header("access_token"),
            Some("v2::b")
        );
    }

    #[test]
    fn a_session_without_a_token_is_refused() {
        let session = WebSession::from_headers([("cookie", "gr_1_accessToken=null")]);
        assert!(provider().account_from_session(session).is_err());
    }
}

/// A real login checked against Blinkit with the bot's own client, to tell a
/// refused login from a blocked client or IP:
/// `DELIVERIES_LOGIN_CURL=<file> cargo test --lib live_login -- --ignored
/// --nocapture`.
#[cfg(test)]
mod live {
    use super::*;
    use crate::modules::deliveries::curl;

    #[tokio::test]
    #[ignore = "calls Blinkit with a real login"]
    async fn live_login() {
        let path = std::env::var("DELIVERIES_LOGIN_CURL").expect("set DELIVERIES_LOGIN_CURL");
        let command = std::fs::read_to_string(path).expect("the cURL file reads");
        let request = curl::parse(&command).expect("the cURL parses");
        let provider = BlinkitProvider::blinkit(&BlinkitConfig::default());
        let account = provider
            .account_from_session(request.session)
            .expect("the session has a login");
        match provider.discover(&account).await {
            Ok(found) => println!("ok: {} order(s) in progress", found.value.len()),
            Err(error) => panic!("refused: {error:?}"),
        }
    }
}
