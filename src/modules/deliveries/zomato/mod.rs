//! The Zomato provider. The tracking link carries the order id (the "tab id")
//! directly, so there's no short-link to resolve. The request shape comes from
//! the APK (version 20.0.7); the response is Zomato's "Crystal" page, read
//! best-effort by the shared [`parse`](super::parse) until a live order's JSON
//! is captured. See `docs/plans/deliveries.md`.

use futures::future::BoxFuture;
use url::Url;

use super::{
    links,
    model::{OrderRef, OrderSnapshot},
    parse::{self, Keys},
    provider::{Account, FetchError, Fetched, Provider},
    settings::ZomatoConfig,
};
use crate::config::Secret;

const ZOMATO_API: &str = "https://api.zomato.com";
const ZOMATO_VERSION: &str = "20.0.7";
/// The User-Agent the app builds; a stand-in device, tunable in settings later.
const USER_AGENT: &str =
    "&source=android_market&version=16&device_manufacturer=samsung&app_type=android_zomato";

const KEYS: Keys = Keys {
    vendor: &["res_name", "restaurant_name", "name"],
    eta: &["eta", "eta_text", "time_text"],
    poll: &["polling_time", "refresh_interval", "poll_interval"],
};

/// The configured Zomato provider.
pub struct ZomatoProvider {
    api_base: String,
    app_version: String,
    api_key: Option<Secret<String>>,
    client_id: Option<String>,
    client: reqwest::Client,
}

impl ZomatoProvider {
    pub fn new(config: &ZomatoConfig) -> Self {
        Self {
            api_base: config
                .api_base
                .clone()
                .unwrap_or_else(|| ZOMATO_API.to_string())
                .trim_end_matches('/')
                .to_string(),
            app_version: config
                .app_version
                .clone()
                .unwrap_or_else(|| ZOMATO_VERSION.to_string()),
            api_key: config.api_key.clone(),
            client_id: config.client_id.clone(),
            client: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .unwrap_or_default(),
        }
    }

    async fn fetch_inner(
        &self,
        order: &OrderRef,
        account: &Account,
    ) -> Result<Fetched<OrderSnapshot>, FetchError> {
        let api_key = self.api_key.as_ref().ok_or_else(|| {
            FetchError::Other("set modules.deliveries.zomato.api_key".to_string())
        })?;

        let mut request = self
            .client
            .post(format!("{}/v2/order/crystal_v2", self.api_base))
            .query(&[("tab_id", order.id.as_str()), ("source", "deeplink")])
            .header("User-Agent", USER_AGENT)
            .header("X-Zomato-API-Key", api_key.expose())
            .header("X-Zomato-App-Version", &self.app_version)
            .header("X-Zomato-UUID", &account.device_uuid)
            .header("X-Zomato-Access-Token", account.access_token.expose())
            .form(&[("postback_params", ""), ("has_explorer_ended", "0")]);
        if let Some(client_id) = &self.client_id {
            request = request.header("X-Zomato-Client-Id", client_id);
        }

        let response = request
            .send()
            .await
            .map_err(|error| FetchError::Network(error.to_string()))?;
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
            return Err(FetchError::NeedsLogin(links::ZOMATO.to_string()));
        }
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
            return Err(FetchError::Gone);
        }
        let text = response
            .text()
            .await
            .map_err(|error| FetchError::Network(error.to_string()))?;
        if !status.is_success() {
            return Err(FetchError::Other(format!("Zomato returned {status}")));
        }
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| FetchError::Other(format!("unparseable response: {error}")))?;
        Ok(Fetched::new(parse::snapshot(&value, &KEYS), None))
    }
}

impl Provider for ZomatoProvider {
    fn id(&self) -> &'static str {
        links::ZOMATO
    }

    fn display_name(&self) -> &'static str {
        "Zomato"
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
}
