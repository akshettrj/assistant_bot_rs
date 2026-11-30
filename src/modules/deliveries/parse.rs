//! Shared best-effort reading of a provider's tracking JSON into an
//! [`OrderSnapshot`], for providers whose responses haven't been captured
//! from a live order yet (Zomato). Once one is, the provider gets its own
//! exact parser (as Blinkit has in `blinkit::parse`).
//!
//! The apps return server-built widget pages, so this walks the tree: the
//! status is the first string that maps to a known state, and the vendor, ETA
//! and polling interval come from their likely keys (each provider passes its
//! own).

use serde_json::Value;

use super::model::{OrderSnapshot, OrderStatus};

/// The provider-specific keys to look under for the softer fields.
pub struct Keys<'a> {
    pub vendor: &'a [&'a str],
    pub eta: &'a [&'a str],
    pub poll: &'a [&'a str],
}

pub fn snapshot(value: &Value, keys: &Keys) -> OrderSnapshot {
    let mut strings = Vec::new();
    collect_strings(value, &mut strings);

    let (status, headline) = strings
        .iter()
        .find_map(|text| {
            let status = OrderStatus::from_keywords(text);
            (status != OrderStatus::Unknown).then(|| (status, text.clone()))
        })
        .unwrap_or((OrderStatus::Unknown, String::new()));

    let mut snapshot = OrderSnapshot::new(status).with_eta(find_string(value, keys.eta));
    snapshot.headline = (!headline.is_empty()).then_some(headline);
    snapshot.vendor = find_string(value, keys.vendor);
    snapshot.poll_after_secs = find_number(value, keys.poll);
    snapshot
}

/// Collects every string value in the tree, in document order.
fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

/// The first non-empty string under any of `keys`, searched depth-first.
fn find_string(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(Value::String(text)) = map.get(*key)
                    && !text.is_empty()
                {
                    return Some(text.clone());
                }
            }
            map.values().find_map(|child| find_string(child, keys))
        }
        Value::Array(items) => items.iter().find_map(|item| find_string(item, keys)),
        _ => None,
    }
}

/// The first numeric value under any of `keys`, searched depth-first.
fn find_number(value: &Value, keys: &[&str]) -> Option<u64> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(found) = map.get(*key).and_then(Value::as_u64) {
                    return Some(found);
                }
            }
            map.values().find_map(|child| find_number(child, keys))
        }
        Value::Array(items) => items.iter().find_map(|item| find_number(item, keys)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const KEYS: Keys = Keys {
        vendor: &["merchant_name", "res_name", "name"],
        eta: &["eta_text", "eta"],
        poll: &["refresh_interval", "polling_time"],
    };

    #[test]
    fn reads_status_vendor_eta_and_interval_from_a_widget_page() {
        let page = json!({
            "order_id": "98765",
            "refresh_interval": 15,
            "order_details": { "merchant_name": "Corner Store" },
            "objects": [
                { "type": "header", "data": { "title": "Order is on the way" } },
                { "type": "eta", "data": { "eta_text": "8 mins" } }
            ]
        });
        let snapshot = snapshot(&page, &KEYS);
        assert_eq!(snapshot.status, OrderStatus::PickedUp);
        assert_eq!(snapshot.headline.as_deref(), Some("Order is on the way"));
        assert_eq!(snapshot.vendor.as_deref(), Some("Corner Store"));
        assert_eq!(snapshot.eta.as_deref(), Some("8 mins"));
        assert_eq!(snapshot.poll_after_secs, Some(15));
    }

    #[test]
    fn an_unrecognised_page_is_unknown_not_an_error() {
        let snapshot = snapshot(&json!({ "objects": [] }), &KEYS);
        assert_eq!(snapshot.status, OrderStatus::Unknown);
        assert!(snapshot.headline.is_none());
    }
}
