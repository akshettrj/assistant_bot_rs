//! A provider's browser session: the request headers its web app sends
//! (cookie included), replayed so the bot fetches as that browser.
//!
//! Some providers (Blinkit) sit behind a bot wall that rejects a bare client,
//! so the whole header set is kept, and cookies the server refreshes
//! (`Set-Cookie`) are merged back in. A session is password-equivalent: its
//! `Debug` shows only header names.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};

/// Headers never replayed: the client sets them itself (`content-type` with
/// the body the bot sends, not the copied request's), and `accept-encoding`
/// would ask for a compression our client doesn't decode.
const SKIPPED: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "accept-encoding",
    "connection",
    "transfer-encoding",
];

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct WebSession {
    /// Lower-cased header names to their values.
    headers: BTreeMap<String, String>,
}

impl WebSession {
    /// A session from `(name, value)` pairs; names are lower-cased and the
    /// ones the client sets itself are dropped.
    pub fn from_headers<N, V>(headers: impl IntoIterator<Item = (N, V)>) -> Self
    where
        N: AsRef<str>,
        V: Into<String>,
    {
        let mut session = Self::default();
        for (name, value) in headers {
            session.set_header(name.as_ref(), value);
        }
        session
    }

    /// Sets (or replaces) a header, unless it's one never replayed.
    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let name = name.trim().to_ascii_lowercase();
        if name.is_empty() || name.starts_with(':') || SKIPPED.contains(&name.as_str()) {
            return;
        }
        self.headers.insert(name, value.into().trim().to_string());
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    /// A cookie's value, percent-decoded.
    pub fn cookie(&self, name: &str) -> Option<String> {
        let (_, value) = cookie_pairs(self.header("cookie")?).find(|(key, _)| *key == name)?;
        let decoded = url::form_urlencoded::parse(format!("v={value}").as_bytes())
            .next()
            .map(|(_, value)| value.into_owned());
        Some(decoded.unwrap_or_else(|| value.to_string()))
    }

    /// Merges `Set-Cookie` header values into the cookie header; returns
    /// whether anything changed. An emptied or expired (`Max-Age=0`) cookie
    /// is removed.
    pub fn merge_set_cookies<'a>(
        &mut self,
        set_cookies: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        let mut cookies: Vec<(String, String)> = self
            .header("cookie")
            .map(|header| {
                cookie_pairs(header)
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut changed = false;
        for set_cookie in set_cookies {
            let mut parts = set_cookie.split(';');
            let pair = parts.next().unwrap_or_default();
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            if name.is_empty() {
                continue;
            }
            let expired = parts.any(|attribute| {
                attribute.trim().split_once('=').is_some_and(|(key, age)| {
                    key.trim().eq_ignore_ascii_case("max-age")
                        && age.trim().parse::<i64>().is_ok_and(|age| age <= 0)
                })
            });
            let existing = cookies.iter().position(|(key, _)| key == name);
            match (existing, value.is_empty() || expired) {
                (Some(index), true) => {
                    cookies.remove(index);
                    changed = true;
                }
                (Some(index), false) if cookies[index].1 != value => {
                    cookies[index].1 = value.to_string();
                    changed = true;
                }
                (None, false) => {
                    cookies.push((name.to_string(), value.to_string()));
                    changed = true;
                }
                _ => {}
            }
        }
        if changed {
            let header = cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ");
            self.headers.insert("cookie".to_string(), header);
        }
        changed
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }
}

impl fmt::Debug for WebSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSession")
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// The `name=value` pairs of a `Cookie` header.
fn cookie_pairs(header: &str) -> impl Iterator<Item = (&str, &str)> {
    header.split(';').filter_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        Some((name.trim(), value.trim()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> WebSession {
        WebSession::from_headers([
            ("Cookie", "a=1; token=v2%3A%3Aabc; b=2"),
            ("Accept-Encoding", "gzip, br"),
            ("Host", "example.test"),
            ("app_client", "consumer_web"),
        ])
    }

    #[test]
    fn headers_are_normalised_and_client_ones_dropped() {
        let session = session();
        assert_eq!(session.header("APP_CLIENT"), Some("consumer_web"));
        assert!(session.header("accept-encoding").is_none());
        assert!(session.header("host").is_none());
    }

    #[test]
    fn cookies_are_read_decoded() {
        let session = session();
        assert_eq!(session.cookie("token").as_deref(), Some("v2::abc"));
        assert_eq!(session.cookie("b").as_deref(), Some("2"));
        assert!(session.cookie("missing").is_none());
    }

    #[test]
    fn set_cookies_merge_into_the_cookie_header() {
        let mut session = session();
        assert!(!session.merge_set_cookies(["a=1; Path=/"]), "unchanged");
        assert!(session.merge_set_cookies(["a=9; Path=/; HttpOnly", "c=3", "b=; Max-Age=0"]));
        assert_eq!(
            session.header("cookie"),
            Some("a=9; token=v2%3A%3Aabc; c=3")
        );
        // Expired with a placeholder value, as servers send to delete one.
        assert!(session.merge_set_cookies(["c=deleted; Max-Age=0; path=/"]));
        assert!(!session.merge_set_cookies(["gone=deleted; Max-Age=0"]));
        assert_eq!(session.header("cookie"), Some("a=9; token=v2%3A%3Aabc"));
    }

    #[test]
    fn debug_hides_values_and_json_round_trips() {
        let session = session();
        assert!(!format!("{session:?}").contains("abc"));
        assert_eq!(WebSession::from_json(&session.to_json()), Some(session));
    }
}
