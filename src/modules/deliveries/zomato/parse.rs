//! Reading the Zomato web app's responses, pinned against ones captured from
//! a live order (`fixtures/`, scrubbed).
//!
//! The tracking poll (`pollCrystalData`) returns `crystalData`, the same
//! "Crystal" page the app shows:
//! - `orderDetails.status`: the state as a code (`IN_KITCHEN_RIDER_ASSIGNED`,
//!   `ON_THE_WAY`, …), the reliable signal;
//! - `orderStatusData`: the lines shown ("ARRIVING IN" / "11 mins" / "On the
//!   way" / "Frank is on the way to your location");
//! - `mapData`: `markers` (`destination`, `source`, `rider` once one is
//!   assigned) and `paths[].polyline`, the road from the restaurant home;
//! - `items.RIDER_INFO_ID[0].title`: the rider's name.
//!
//! The order list (`user/orders`) has `entities.ORDER.<id>` with the
//! `hashId` (the tracking code), a `deliveryStatus` (1 not placed,
//! 2 confirmed, 3 en route, 4 delivered) and its label.

use serde_json::Value;

use crate::modules::deliveries::{
    links,
    model::{LatLon, OrderRef, OrderSnapshot, OrderStatus, Rider},
    polyline,
};

/// The order list's `deliveryStatus` for a delivered order.
const LIST_DELIVERED: i64 = 4;
/// The order list's states of an order in progress (confirmed, en route).
const LIST_IN_PROGRESS: [i64; 2] = [2, 3];

/// The tracking poll as a snapshot; `None` when it carries no order (the
/// order has left tracking, or a page shape we don't know).
pub fn track(page: &Value) -> Option<OrderSnapshot> {
    let crystal = &page["crystalData"];
    let details = &crystal["orderDetails"];
    let code = details["status"].as_str().filter(|code| !code.is_empty())?;
    let lines = &crystal["orderStatusData"];
    let line = |key: &str| text(&lines[key]);

    let status = match status_from_code(code) {
        OrderStatus::Unknown => line("subtitle2")
            .as_deref()
            .map_or(OrderStatus::Unknown, OrderStatus::from_keywords),
        // At the door the code stays ON_THE_WAY; the lines turn to "Arriving
        // soon" / "Frank is at your location". (Not the title: "ARRIVING IN"
        // heads every ETA.)
        OrderStatus::PickedUp
            if ["subtitle1", "subtitle2"].iter().any(|key| {
                line(key)
                    .is_some_and(|text| OrderStatus::from_keywords(&text) == OrderStatus::Arriving)
            }) =>
        {
            OrderStatus::Arriving
        }
        status => status,
    };
    // "ARRIVING IN" + "11 mins" → "Arriving in 11 mins".
    let eta = line("subtitle1").map(|value| match line("title") {
        Some(title) if title.to_lowercase().starts_with("arriving") => {
            format!("Arriving in {value}")
        }
        _ => value,
    });

    let mut snapshot = OrderSnapshot::new(status).with_eta(eta.filter(|_| !status.is_final()));
    snapshot.headline = line("subtitle2");
    snapshot.subtitle = line("subtitle3");
    snapshot.vendor = details["resName"]
        .as_str()
        .or_else(|| crystal["headerData"]["subtitle1"]["text"].as_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string);
    snapshot.label = details["tabId"].as_u64().map(|id| format!("#{id}"));

    let map = &crystal["mapData"];
    for marker in map["markers"].as_array().into_iter().flatten() {
        let position = marker["latitude"]
            .as_f64()
            .zip(marker["longitude"].as_f64())
            .and_then(|(lat, lon)| LatLon::new(lat, lon));
        match marker["type"].as_str() {
            Some("destination") => snapshot.home = position,
            Some("source") => snapshot.store = position,
            Some("rider") => {
                snapshot.rider = Some(Rider {
                    name: text(&crystal["items"]["RIDER_INFO_ID"][0]["title"]),
                    position,
                })
            }
            _ => {}
        }
    }
    snapshot.route = map["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|path| path["polyline"].as_str())
        .find_map(|line| polyline::decode(line).filter(|points| points.len() >= 2))
        .unwrap_or_default();
    Some(snapshot)
}

/// The owner's orders in progress on the order list, newest first.
pub fn active_orders(page: &Value) -> Vec<OrderRef> {
    let mut orders: Vec<(u64, OrderRef)> = listed(page)
        .filter(|order| {
            let tracking = order["summarySection"]["crystalPageUrl"]
                .as_str()
                .is_some_and(|url| !url.is_empty());
            let in_progress = order["deliveryDetails"]["deliveryStatus"]
                .as_i64()
                .is_some_and(|status| LIST_IN_PROGRESS.contains(&status));
            tracking || in_progress
        })
        .filter_map(|order| {
            let hash = order["hashId"].as_str().filter(|hash| !hash.is_empty())?;
            let id = order["orderId"].as_u64().unwrap_or_default();
            Some((id, OrderRef::new(links::ZOMATO, hash)))
        })
        .collect();
    orders.sort_by_key(|(id, _)| std::cmp::Reverse(*id));
    orders.into_iter().map(|(_, order)| order).collect()
}

/// How an order ended, from the order list: delivered or cancelled with its
/// label, or `None` while it's in progress (or not listed).
pub fn final_status(page: &Value, hash: &str) -> Option<OrderSnapshot> {
    let order = listed(page).find(|order| order["hashId"] == hash)?;
    let delivery = &order["deliveryDetails"];
    let label = delivery["deliveryLabel"].as_str().unwrap_or_default();
    let status = if delivery["deliveryStatus"].as_i64() == Some(LIST_DELIVERED) {
        OrderStatus::Delivered
    } else {
        match OrderStatus::from_keywords(label) {
            status @ (OrderStatus::Delivered | OrderStatus::Cancelled) => status,
            _ if label.to_lowercase().contains("fail") || label.contains("Refund") => {
                OrderStatus::Cancelled
            }
            _ => return None,
        }
    };
    let mut snapshot = OrderSnapshot::new(status);
    snapshot.headline = delivery["deliveryMessage"]
        .as_str()
        .filter(|message| !message.is_empty())
        .map(str::to_string);
    snapshot.vendor = order["resInfo"]["name"].as_str().map(str::to_string);
    Some(snapshot)
}

/// Whether the order list is a logged-in user's (a logged-out one has no
/// order entities).
pub fn is_order_list(page: &Value) -> bool {
    page["entities"]["ORDER"].is_object()
}

fn listed(page: &Value) -> impl Iterator<Item = &Value> {
    page["entities"]["ORDER"]
        .as_object()
        .into_iter()
        .flat_map(|orders| orders.values())
}

/// The state codes seen live, and their likely relatives by name. The
/// rider reaching the *restaurant* (`IN_KITCHEN_RIDER_ARRIVED`) is not the
/// order arriving.
fn status_from_code(code: &str) -> OrderStatus {
    let code = code.to_ascii_uppercase();
    let has = |part: &str| code.contains(part);
    if has("DELIVERED") {
        OrderStatus::Delivered
    } else if has("CANCEL") || has("REJECT") || has("FAIL") {
        OrderStatus::Cancelled
    } else if has("IN_KITCHEN") || has("PREPAR") {
        if has("RIDER_ARRIVED") || has("READY") {
            OrderStatus::Ready
        } else {
            OrderStatus::Preparing
        }
    } else if has("READY") {
        OrderStatus::Ready
    } else if has("ARRIV") || has("REACHED") || has("NEAR") || has("AT_DOOR") {
        OrderStatus::Arriving
    } else if has("ON_THE_WAY") || has("PICKED") || has("OUT_FOR_DELIVERY") || has("DISPATCH") {
        OrderStatus::PickedUp
    } else if has("CONFIRMED") || has("PLACED") || has("ACCEPTED") || has("CREATED") {
        OrderStatus::Placed
    } else {
        OrderStatus::Unknown
    }
}

/// A `{ "text": … }` object's text, whitespace collapsed.
fn text(value: &Value) -> Option<String> {
    let text = value["text"].as_str()?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fixture(name: &str) -> Value {
        let text = match name {
            "preparing" => include_str!("fixtures/track_preparing.json"),
            "rider_assigned" => include_str!("fixtures/track_rider_assigned.json"),
            "rider_at_restaurant" => include_str!("fixtures/track_rider_at_restaurant.json"),
            "on_the_way" => include_str!("fixtures/track_on_the_way.json"),
            "at_door" => include_str!("fixtures/track_at_door.json"),
            "delivered" => include_str!("fixtures/track_delivered.json"),
            "orders" => include_str!("fixtures/orders.json"),
            _ => unreachable!("no fixture {name}"),
        };
        serde_json::from_str(text).expect("a fixture parses")
    }

    #[test]
    fn the_lifecycle_maps_onto_statuses() {
        for (name, status, eta, rider) in [
            ("preparing", OrderStatus::Preparing, Some(28), false),
            ("rider_assigned", OrderStatus::Preparing, Some(18), true),
            ("rider_at_restaurant", OrderStatus::Ready, Some(16), true),
            ("on_the_way", OrderStatus::PickedUp, Some(11), true),
            // The code stays ON_THE_WAY at the door; the lines tell.
            ("at_door", OrderStatus::Arriving, None, true),
            ("delivered", OrderStatus::Delivered, None, false),
        ] {
            let snapshot = track(&fixture(name)).unwrap_or_else(|| panic!("{name} parses"));
            assert_eq!(snapshot.status, status, "{name}");
            assert_eq!(snapshot.eta_minutes, eta, "{name}");
            assert_eq!(snapshot.rider.is_some(), rider, "{name}");
        }
    }

    #[test]
    fn the_door_and_the_delivery_read_their_lines() {
        let door = track(&fixture("at_door")).unwrap();
        assert_eq!(door.eta.as_deref(), Some("Arriving soon"));
        assert_eq!(door.headline.as_deref(), Some("Frank is at your location"));

        let delivered = track(&fixture("delivered")).unwrap();
        // No ETA on a delivered order ("Delivered at Home" isn't one).
        assert!(delivered.eta.is_none());
        assert_eq!(
            delivered.subtitle.as_deref(),
            Some("Your order was delivered by Frank")
        );
    }

    #[test]
    fn the_page_carries_lines_names_positions_and_the_route() {
        let snapshot = track(&fixture("on_the_way")).unwrap();
        assert_eq!(snapshot.headline.as_deref(), Some("On the way"));
        assert_eq!(snapshot.eta.as_deref(), Some("Arriving in 11 mins"));
        assert_eq!(
            snapshot.subtitle.as_deref(),
            Some("Frank is on the way to your location")
        );
        assert_eq!(snapshot.vendor.as_deref(), Some("Spice Route"));
        assert_eq!(snapshot.label.as_deref(), Some("#1000000001"));
        assert_eq!(snapshot.home, LatLon::new(28.40, 77.00));
        assert_eq!(snapshot.store, LatLon::new(28.43, 77.03));
        let rider = snapshot.rider.as_ref().unwrap();
        assert_eq!(rider.name.as_deref(), Some("Frank"));
        assert_eq!(rider.position, LatLon::new(28.415, 77.016));
        // The road runs from the restaurant to home.
        assert_eq!(snapshot.route.len(), 4);
        assert_eq!(snapshot.route.first().copied(), snapshot.store);
        assert_eq!(snapshot.route.last().copied(), snapshot.home);
    }

    #[test]
    fn codes_map_onto_statuses() {
        for (code, status) in [
            ("CONFIRMED", OrderStatus::Placed),
            ("IN_KITCHEN_RIDER_NOT_ASSIGNED", OrderStatus::Preparing),
            ("IN_KITCHEN_RIDER_ARRIVED", OrderStatus::Ready),
            ("ON_THE_WAY", OrderStatus::PickedUp),
            ("RIDER_ARRIVED", OrderStatus::Arriving),
            ("DELIVERED", OrderStatus::Delivered),
            ("CANCELLED", OrderStatus::Cancelled),
            ("SOMETHING_NEW", OrderStatus::Unknown),
        ] {
            assert_eq!(status_from_code(code), status, "{code}");
        }
    }

    #[test]
    fn an_unknown_code_falls_back_to_the_status_line() {
        let mut page = fixture("on_the_way");
        page["crystalData"]["orderDetails"]["status"] = json!("SOMETHING_NEW");
        assert_eq!(track(&page).unwrap().status, OrderStatus::PickedUp);
    }

    #[test]
    fn a_poll_without_an_order_is_none() {
        assert!(track(&json!({"crystalData": {}})).is_none());
        assert!(track(&json!({})).is_none());
    }

    #[test]
    fn the_order_list_gives_the_orders_in_progress() {
        let page = fixture("orders");
        assert!(is_order_list(&page));
        let orders = active_orders(&page);
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].id, "Ab12Cd34");
        assert_eq!(orders[0].provider, links::ZOMATO);
        assert!(!is_order_list(&json!({"entities": {}})));
    }

    #[test]
    fn the_order_list_tells_how_an_order_ended() {
        let page = fixture("orders");
        let delivered = final_status(&page, "Zz98Yy76").unwrap();
        assert_eq!(delivered.status, OrderStatus::Delivered);
        assert_eq!(delivered.vendor.as_deref(), Some("Corner Cafe"));
        // Still in progress, and not listed.
        assert!(final_status(&page, "Ab12Cd34").is_none());
        assert!(final_status(&page, "Nope0000").is_none());
    }
}
