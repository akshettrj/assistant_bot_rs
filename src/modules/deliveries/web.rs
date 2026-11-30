//! Calling a provider's web app as the owner's browser: the request carries
//! every header of the pasted session (cookie included), cookies the server
//! refreshes are merged back, and a refusal is told apart: the provider's
//! bot protection (Cloudflare, Akamai: an HTML page) versus the API refusing
//! the login (JSON).
//!
//! The providers' bot walls also refuse HTTP/1.1 clients, so the client
//! speaks HTTP/2 (negotiated over ALPN).

use std::time::Duration;

use reqwest::{
    RequestBuilder, StatusCode,
    header::{CONTENT_TYPE, SET_COOKIE},
};
use serde_json::Value;

use super::{
    provider::{FetchError, Fetched},
    session::WebSession,
};

const TIMEOUT: Duration = Duration::from_secs(20);

/// One provider's web client.
pub struct WebClient {
    provider: &'static str,
    display_name: &'static str,
    client: reqwest::Client,
}

impl WebClient {
    pub fn new(provider: &'static str, display_name: &'static str) -> Self {
        Self {
            provider,
            display_name,
            client: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .build()
                .unwrap_or_default(),
        }
    }

    pub fn get(&self, url: &str) -> RequestBuilder {
        self.client.get(url)
    }

    pub fn post(&self, url: &str) -> RequestBuilder {
        self.client.post(url)
    }

    pub fn needs_login(&self) -> FetchError {
        FetchError::NeedsLogin(self.provider.to_string())
    }

    /// Sends `request` with `session`'s headers, except the ones in `own`,
    /// which the caller sets itself (`header` appends, so they'd be sent
    /// twice). Returns the JSON, and the session when the server refreshed
    /// its cookies.
    pub async fn send_json(
        &self,
        request: RequestBuilder,
        session: &WebSession,
        own: &[&str],
    ) -> Result<Fetched<Value>, FetchError> {
        let mut request = request;
        for (name, value) in session.headers().filter(|(name, _)| !own.contains(name)) {
            request = request.header(name, value);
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
                let headers = response.headers();
                let blocked = headers.contains_key("cf-mitigated")
                    || headers
                        .get(CONTENT_TYPE)
                        .and_then(|value| value.to_str().ok())
                        .is_some_and(|kind| kind.starts_with("text/html"));
                tracing::warn!(provider = self.provider, %status, blocked, "a request was refused");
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
}
