//! Reading the Blinkit web app's pages, pinned against responses captured
//! from a live order (`fixtures/`, scrubbed).
//!
//! The tracking page (`crystal_track_order`) is a list of widgets ("snippets").
//! While the order is live, a `crystal_map_snippet_v2` carries the status line
//! (`title`), the ETA (`expanded_subtitle`, "Arriving in 13 minutes" or
//! "Almost at your doorstep") and the map's markers (`destination`, `source`,
//! `rider`; `0,0` until known). Once delivered that snippet is gone and the
//! page carries `tracking.common_attributes.order_status` instead. The order
//! list (`order_history`) carries the same `order_status` per order, with a
//! `grofers://track-order?cart_id=…&order_id=…` deeplink.

use serde_json::Value;
use url::Url;

use crate::modules::deliveries::model::{
    LatLon, OrderRef, OrderSnapshot, OrderStatus, Rider, eta_minutes,
};

const MAP_SNIPPET: &str = "crystal_map_snippet_v2";
const HEADER_SNIPPET: &str = "header_type_4";
/// The text the rider introduces themselves with: "I'm <name>, your delivery
/// partner".
const RIDER_INTRO: (&str, &str) = ("I'm ", ", your delivery partner");

/// The tracking page as a snapshot; `None` when it holds neither the map
/// snippet nor an order status (a page shape we don't know).
pub fn track(page: &Value) -> Option<OrderSnapshot> {
    let snippets = snippets(page);
    let order_status = snippets.iter().find_map(order_status);
    let map = snippets
        .iter()
        .find(|snippet| snippet["widget_type"] == MAP_SNIPPET)
        .map(|snippet| &snippet["data"]);

    let mut snapshot = match (map, order_status) {
        (Some(map), status) => {
            let mut snapshot = from_map(map);
            // The enum wins once it's final (the map lingers briefly).
            if let Some(status) = status.filter(|status| status.is_final()) {
                snapshot.status = status;
            }
            snapshot
        }
        (None, Some(status)) => {
            let mut snapshot = OrderSnapshot::new(status);
            snapshot.headline = snippets
                .iter()
                .filter(|snippet| snippet["widget_type"] == HEADER_SNIPPET)
                .find_map(|snippet| text(&snippet["data"]["title"]));
            snapshot
        }
        (None, None) => return None,
    };

    snapshot.label = snippets
        .iter()
        .filter(|snippet| snippet["widget_type"] == HEADER_SNIPPET)
        .find_map(|snippet| text(&snippet["data"]["bottom_text"]["text_data"]))
        .map(|label| {
            label
                .rsplit_once(" - ")
                .map_or(label.clone(), |(_, id)| id.to_string())
        });
    if let Some(name) = rider_name(page)
        && let Some(rider) = snapshot.rider.as_mut()
    {
        rider.name = Some(name);
    }
    snapshot.poll_after_secs = poll_interval(page);
    Some(snapshot)
}

/// The owner's orders still in progress on `order_history`, as refs for
/// `provider` (Blinkit and Bistro share the shape).
pub fn active_orders(page: &Value, provider: &str) -> Vec<OrderRef> {
    let mut orders: Vec<OrderRef> = Vec::new();
    for attributes in snippets(page)
        .iter()
        .map(|snippet| &snippet["tracking"]["common_attributes"])
    {
        let Some(order_id) = string(&attributes["order_id"]) else {
            continue;
        };
        let status = attributes["order_status"].as_str().unwrap_or_default();
        if status.is_empty() || status_from_enum(status).is_some_and(OrderStatus::is_final) {
            continue;
        }
        let mut order = OrderRef::new(provider, order_id);
        if let Some(cart_id) = attributes["deeplink"]
            .as_str()
            .and_then(|link| Url::parse(link).ok())
            .and_then(|link| {
                link.query_pairs()
                    .find(|(key, _)| key == "cart_id")
                    .map(|(_, value)| value.into_owned())
            })
        {
            order = order.with_param("cart_id", cart_id);
        }
        if !orders.iter().any(|known| known.same_order(&order)) {
            orders.push(order);
        }
    }
    orders
}

/// The status and positions from the live map snippet.
fn from_map(map: &Value) -> OrderSnapshot {
    let headline = text(&map["title"]);
    let eta = text(&map["expanded_subtitle"]).or_else(|| text(&map["subtitle"]));
    let mut status = headline
        .as_deref()
        .map_or(OrderStatus::Unknown, OrderStatus::from_keywords);
    // The title stays "on the way" while the ETA line turns to "Almost at
    // your doorstep": that's the arrival.
    if status == OrderStatus::PickedUp
        && let Some(eta) = eta.as_deref()
        && eta_minutes(eta).is_none()
        && OrderStatus::from_keywords(eta) == OrderStatus::Arriving
    {
        status = OrderStatus::Arriving;
    }

    let mut snapshot = OrderSnapshot::new(status).with_eta(eta);
    snapshot.headline = headline;
    let markers = map["map_data"]["markers"].as_array();
    for marker in markers.into_iter().flatten() {
        let has_position = marker["latitude"].is_number() && marker["longitude"].is_number();
        let position = marker["latitude"]
            .as_f64()
            .zip(marker["longitude"].as_f64())
            .and_then(|(lat, lon)| LatLon::new(lat, lon));
        match marker["type"].as_str() {
            Some("destination") => snapshot.home = position,
            Some("source") => snapshot.store = position,
            // The rider marker appears once one is assigned, at the store's
            // position until they move.
            Some("rider") if has_position => {
                snapshot.rider = Some(Rider {
                    name: None,
                    position,
                })
            }
            _ => {}
        }
    }
    snapshot
}

fn snippets(page: &Value) -> &[Value] {
    page["response"]["snippets"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn order_status(snippet: &Value) -> Option<OrderStatus> {
    snippet["tracking"]["common_attributes"]["order_status"]
        .as_str()
        .and_then(status_from_enum)
}

/// The order-list enum: `APPROVED`, `PICKING_STARTED`, …, `DELIVERED`.
/// Only the states seen live are mapped exactly; the rest go by keyword.
fn status_from_enum(status: &str) -> Option<OrderStatus> {
    let status = status.to_ascii_uppercase();
    Some(match status.as_str() {
        "DELIVERED" => OrderStatus::Delivered,
        "APPROVED" | "CREATED" | "PLACED" => OrderStatus::Placed,
        "PICKING_STARTED" | "PICKED" | "PACKED" | "BILLED" => OrderStatus::Preparing,
        _ if status.contains("CANCEL") || status.contains("REJECT") => OrderStatus::Cancelled,
        _ if status.contains("DELIVERY") || status.contains("DISPATCH") => OrderStatus::PickedUp,
        _ => return None,
    })
}

/// A `{ "text": … }` object's text, whitespace collapsed.
fn text(value: &Value) -> Option<String> {
    let text = value["text"].as_str()?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

/// A string or number as text (ids come as either).
fn string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The rider's name from their introduction line, anywhere on the page.
fn rider_name(page: &Value) -> Option<String> {
    match page {
        Value::String(text) => {
            let (before, after) = RIDER_INTRO;
            let start = text.find(before)? + before.len();
            let end = start + text[start..].find(after)?;
            let name = text[start..end].trim();
            (!name.is_empty() && name.len() <= 40).then(|| name.to_string())
        }
        Value::Array(items) => items.iter().find_map(rider_name),
        Value::Object(map) => map.values().find_map(rider_name),
        _ => None,
    }
}

/// The page's own refresh interval, in seconds.
fn poll_interval(page: &Value) -> Option<u64> {
    page["response"]["page_actions"]
        .as_array()?
        .iter()
        .find(|action| action["interaction_id"] == "polling")
        .and_then(|action| action["repeating_action"]["duration"].as_u64())
        .map(|millis| (millis / 1000).max(1))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fixture(name: &str) -> Value {
        let text = match name {
            "confirmed" => include_str!("fixtures/track_confirmed.json"),
            "packed" => include_str!("fixtures/track_packed.json"),
            "on_the_way" => include_str!("fixtures/track_out_for_delivery.json"),
            "almost" => include_str!("fixtures/track_almost_doorstep.json"),
            "be_ready" => include_str!("fixtures/track_be_ready.json"),
            "delivered" => include_str!("fixtures/track_delivered.json"),
            "history" => include_str!("fixtures/order_history.json"),
            _ => unreachable!("no fixture {name}"),
        };
        serde_json::from_str(text).expect("a fixture parses")
    }

    #[test]
    fn the_lifecycle_maps_onto_statuses() {
        for (name, status, eta) in [
            ("confirmed", OrderStatus::Placed, Some(19)),
            ("packed", OrderStatus::Preparing, Some(13)),
            ("on_the_way", OrderStatus::PickedUp, Some(10)),
            ("almost", OrderStatus::Arriving, None),
            ("be_ready", OrderStatus::Arriving, None),
            ("delivered", OrderStatus::Delivered, None),
        ] {
            let snapshot = track(&fixture(name)).unwrap_or_else(|| panic!("{name} parses"));
            assert_eq!(snapshot.status, status, "{name}");
            assert_eq!(snapshot.eta_minutes, eta, "{name}");
        }
    }

    #[test]
    fn the_live_page_carries_eta_label_poll_and_positions() {
        let confirmed = track(&fixture("confirmed")).unwrap();
        assert_eq!(confirmed.headline.as_deref(), Some("Order is confirmed"));
        assert_eq!(confirmed.eta.as_deref(), Some("Arriving in 19 minutes"));
        assert_eq!(confirmed.label.as_deref(), Some("#ORD00000000001"));
        assert_eq!(confirmed.poll_after_secs, Some(10));
        // Unknown (0,0) positions are dropped; no rider before packing.
        assert!(!confirmed.has_map());
        assert!(confirmed.rider.is_none());

        let packed = track(&fixture("packed")).unwrap();
        assert!(
            packed.rider.is_some(),
            "the rider marker appears at packing"
        );

        let moving = track(&fixture("on_the_way")).unwrap();
        assert_eq!(moving.home, LatLon::new(28.40, 77.00));
        assert_eq!(moving.store, LatLon::new(28.47, 77.08));
        assert_eq!(moving.rider_position(), LatLon::new(28.46, 77.06));
    }

    #[test]
    fn the_delivered_page_reads_its_headline() {
        let delivered = track(&fixture("delivered")).unwrap();
        assert_eq!(
            delivered.headline.as_deref(),
            Some("Order arrived in 20 minutes")
        );
        assert!(delivered.is_final());
    }

    #[test]
    fn the_rider_name_comes_from_their_introduction() {
        let mut page = fixture("on_the_way");
        page["response"]["snippets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"data": {"title": {"text": "I'm Frank, your delivery partner"}}}));
        let snapshot = track(&page).unwrap();
        assert_eq!(
            snapshot.rider.and_then(|rider| rider.name).as_deref(),
            Some("Frank")
        );
    }

    #[test]
    fn an_unknown_page_is_none() {
        assert!(track(&json!({"response": {"snippets": []}})).is_none());
        assert!(track(&json!({})).is_none());
    }

    #[test]
    fn order_history_lists_only_active_orders_with_their_cart() {
        let orders = active_orders(&fixture("history"), "blinkit");
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].id, "111");
        assert_eq!(orders[0].param("cart_id"), Some("222"));
        assert_eq!(orders[0].provider, "blinkit");
    }
}
