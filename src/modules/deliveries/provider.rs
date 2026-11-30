//! The [`Provider`] trait every app implements, plus the login [`Account`] and
//! the [`FetchError`] a fetch can fail with.
//!
//! A new app is a new `Provider`: it recognises its links, fetches an order
//! (and, when it can, lists the owner's active orders), mapping its API onto
//! the shared [`OrderSnapshot`](super::model). The module, the card and the
//! poller never see an app's JSON.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use url::Url;

use super::{
    model::{OrderRef, OrderSnapshot},
    session::WebSession,
};
use crate::config::Secret;

/// A logged-in account for one provider, kept in the database.
#[derive(Clone, Debug)]
pub struct Account {
    pub provider: String,
    pub access_token: Secret<String>,
    pub refresh_token: Option<Secret<String>>,
    /// The app-install id the provider's API expects alongside the token.
    pub device_uuid: String,
    /// The browser session, for providers fetched through their web app.
    pub session: Option<WebSession>,
    /// When the access token stops working, when the provider says.
    pub expires_at: Option<DateTime<Utc>>,
}

impl Account {
    /// Whether the access token has expired by `now` (tokens without an
    /// expiry are assumed valid; a `NeedsLogin` on use corrects that).
    pub fn is_expired(&self, now: DateTime<Utc>) -> bool {
        self.expires_at.is_some_and(|expiry| expiry <= now)
    }
}

/// A fetch's result, plus the account's session when the provider refreshed
/// it (new cookies), so the caller can store it.
#[derive(Debug)]
pub struct Fetched<T> {
    pub value: T,
    pub session: Option<WebSession>,
}

impl<T> Fetched<T> {
    pub fn new(value: T, session: Option<WebSession>) -> Self {
        Self { value, session }
    }
}

/// Why a fetch failed, which tells the poller whether to retry, ask the owner
/// to log in, or give up on the order.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// A transport problem; retry later.
    #[error("couldn't reach {0}")]
    Network(String),
    /// The token is missing or rejected; the provider needs a fresh login.
    #[error("not logged in to {0}")]
    NeedsLogin(String),
    /// The order is unknown or expired; stop tracking it.
    #[error("the order is no longer available")]
    Gone,
    /// The provider's bot protection refused the request (not the login);
    /// retry later, or from elsewhere.
    #[error("{0}")]
    Blocked(String),
    /// The provider can't do this (e.g. list orders).
    #[error("{0}")]
    Unsupported(String),
    /// Anything else (a shape we couldn't parse); retry a few times.
    #[error("{0}")]
    Other(String),
}

impl FetchError {
    /// Whether polling the same order again might succeed.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Blocked(_) | Self::Other(_))
    }

    /// Whether the owner must log in again before this order can be fetched.
    pub fn needs_login(&self) -> bool {
        matches!(self, Self::NeedsLogin(_))
    }
}

/// One delivery app.
pub trait Provider: Send + Sync {
    /// The stable id used in links, settings and the database (`blinkit`).
    fn id(&self) -> &'static str;

    /// The name shown to the user ("Blinkit").
    fn display_name(&self) -> &'static str;

    /// How to log in, shown when there's no account.
    fn login_help(&self) -> String {
        format!(
            "/deliveries login {} curl <a request copied from the logged-in web app as cURL>",
            self.id()
        )
    }

    /// Recognise one of this provider's links; `None` if it isn't one.
    fn parse_link(&self, url: &Url) -> Option<OrderRef>;

    /// Fetch the current state of `order` as `account`.
    fn fetch<'a>(
        &'a self,
        order: &'a OrderRef,
        account: &'a Account,
    ) -> BoxFuture<'a, Result<Fetched<OrderSnapshot>, FetchError>>;

    /// The owner's orders still in progress, for tracking without a link.
    fn discover<'a>(
        &'a self,
        _account: &'a Account,
    ) -> BoxFuture<'a, Result<Fetched<Vec<OrderRef>>, FetchError>> {
        let name = self.display_name();
        Box::pin(async move {
            Err(FetchError::Unsupported(format!(
                "{name} can't list your orders; send the order's tracking link"
            )))
        })
    }

    /// An account from a pasted browser session (`/deliveries login <id>
    /// curl …`), for providers fetched through their web app.
    fn account_from_session(&self, _session: WebSession) -> Result<Account, String> {
        Err(format!(
            "{} doesn't take a browser login",
            self.display_name()
        ))
    }
}

/// The configured providers, by id.
#[derive(Clone, Default)]
pub struct Providers {
    list: Vec<Arc<dyn Provider>>,
}

impl Providers {
    pub fn new(list: Vec<Arc<dyn Provider>>) -> Self {
        Self { list }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn Provider>> {
        self.list
            .iter()
            .find(|provider| provider.id() == id)
            .cloned()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn Provider>> {
        self.list.iter()
    }

    /// The first provider whose link `url` is, with the parsed order.
    pub fn detect(&self, url: &Url) -> Option<(Arc<dyn Provider>, OrderRef)> {
        self.list.iter().find_map(|provider| {
            provider
                .parse_link(url)
                .map(|order| (provider.clone(), order))
        })
    }
}
