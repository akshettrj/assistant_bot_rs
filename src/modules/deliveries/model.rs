//! The provider-agnostic order model and the pure event diff.
//!
//! Every provider ([`super::provider::Provider`]) maps its own API onto these
//! types, so the module, the card and the poller never deal with an app's
//! JSON. See `docs/plans/deliveries.md`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Which app an order belongs to and how to fetch it there.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct OrderRef {
    /// The provider's id, e.g. `zomato`, `blinkit`, `bistro`.
    pub provider: String,
    /// The order's id in that provider (Zomato: the tab id; the Blinkit
    /// family: `order_id`). Empty when a short link must be resolved first.
    pub id: String,
    /// Extra parameters a link carried that the provider needs to fetch (the
    /// Blinkit family's `cart_id`), and, for an unresolved short link, `url`
    /// with the original link.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, String>,
}

impl OrderRef {
    pub fn new(provider: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            id: id.into(),
            params: BTreeMap::new(),
        }
    }

    /// A short link whose order id is only known once the provider resolves
    /// it: the link is kept in `url`.
    pub fn unresolved(provider: impl Into<String>, url: impl Into<String>) -> Self {
        Self::new(provider, String::new()).with_param("url", url)
    }

    /// Whether the order id still has to be resolved from a short link.
    pub fn is_unresolved(&self) -> bool {
        self.id.is_empty()
    }

    pub fn with_param(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.params.insert(key.into(), value.into());
        self
    }

    pub fn param(&self, key: &str) -> Option<&str> {
        self.params.get(key).map(String::as_str)
    }

    /// Whether both refs name the same order (the params may differ, e.g. a
    /// link that carried an extra tracking parameter).
    pub fn same_order(&self, other: &Self) -> bool {
        !self.is_unresolved() && self.provider == other.provider && self.id == other.id
    }
}

/// Where an order is in its life, mapped from each provider's own states.
///
/// The ordering is the normal progression, so [`OrderStatus::rank`] drives the
/// timeline on the card and tells a real advance from a flap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    /// Placed, not yet acknowledged by the vendor.
    Placed,
    /// The vendor is preparing (or packing) it.
    Preparing,
    /// Ready, waiting for a rider, or the rider is at the vendor.
    Ready,
    /// Picked up, on the way.
    PickedUp,
    /// Close to the destination.
    Arriving,
    /// Delivered. Final.
    Delivered,
    /// Cancelled. Final.
    Cancelled,
    /// A state the provider reported that we don't map yet.
    Unknown,
}

impl OrderStatus {
    /// Whether the order has reached a state it won't leave.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Delivered | Self::Cancelled)
    }

    /// The order on the delivery timeline (`Unknown` and `Cancelled` sit
    /// outside it, so they share rank 0).
    pub fn rank(self) -> u8 {
        match self {
            Self::Unknown | Self::Cancelled => 0,
            Self::Placed => 1,
            Self::Preparing => 2,
            Self::Ready => 3,
            Self::PickedUp => 4,
            Self::Arriving => 5,
            Self::Delivered => 6,
        }
    }

    /// Maps a provider's status line onto a status; unrecognised text is
    /// [`OrderStatus::Unknown`].
    ///
    /// The checks run from the end of the timeline backwards, so a line
    /// naming two states ("packed, waiting for a rider") lands on the later
    /// one. "Arrived" is a delivery ("Order arrived in 20 minutes"), and
    /// "collect"/"doorstep" mean the rider is at the door, not that the
    /// order is ready at the store.
    pub fn from_keywords(text: &str) -> Self {
        let text = text.to_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
        if has(&["delivered", "arrived", "enjoy your"]) {
            Self::Delivered
        } else if has(&["cancel"]) {
            Self::Cancelled
        } else if has(&[
            "doorstep",
            "collect",
            "at your door",
            "at your location",
            "arriv",
            "nearby",
            "reaching",
            "almost",
        ]) {
            Self::Arriving
        } else if has(&["on the way", "on its way", "picked", "out for delivery"]) {
            Self::PickedUp
        } else if has(&["ready", "waiting for", "assigned"]) {
            Self::Ready
        } else if has(&["prepar", "packing", "packed", "cooking", "being made"]) {
            Self::Preparing
        } else if has(&["placed", "confirmed", "received", "accepted"]) {
            Self::Placed
        } else {
            Self::Unknown
        }
    }

    /// A short label for the card and messages.
    pub fn label(self) -> &'static str {
        match self {
            Self::Placed => "Placed",
            Self::Preparing => "Preparing",
            Self::Ready => "Ready",
            Self::PickedUp => "Picked up",
            Self::Arriving => "Arriving",
            Self::Delivered => "Delivered",
            Self::Cancelled => "Cancelled",
            Self::Unknown => "Tracking",
        }
    }

    /// The name stored in the database, for listing.
    pub fn name(self) -> &'static str {
        match self {
            Self::Placed => "placed",
            Self::Preparing => "preparing",
            Self::Ready => "ready",
            Self::PickedUp => "picked_up",
            Self::Arriving => "arriving",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

/// A point on the map.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct LatLon {
    pub lat: f64,
    pub lon: f64,
}

impl LatLon {
    /// A valid position, or `None` for out-of-range values and for `0,0`,
    /// which the apps send for "not known yet".
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        let valid = lat.is_finite()
            && lon.is_finite()
            && (-85.0..=85.0).contains(&lat)
            && (-180.0..=180.0).contains(&lon)
            && (lat, lon) != (0.0, 0.0);
        valid.then_some(Self { lat, lon })
    }

    /// The position rounded to about 10 m, so jitter doesn't redraw the map.
    fn key(self) -> String {
        format!("{:.4},{:.4}", self.lat, self.lon)
    }
}

/// The delivery partner, once one is assigned.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct Rider {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The latest position, when the provider reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<LatLon>,
}

/// What one fetch of an order says.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct OrderSnapshot {
    pub status: OrderStatus,
    /// The provider's own status line, e.g. "Order is on the way".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// The estimated arrival, as the provider's text ("Arriving in 12
    /// minutes", "Almost at your doorstep").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta: Option<String>,
    /// The minutes in [`Self::eta`], when it has a number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_minutes: Option<u32>,
    /// The restaurant or store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    /// The provider's order label, e.g. `#ORD123`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rider: Option<Rider>,
    /// Where the order goes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<LatLon>,
    /// Where the order comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<LatLon>,
    /// The road route the provider plans (Zomato: store → home), when it
    /// sends one; the map draws it instead of a straight line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub route: Vec<LatLon>,
    /// How many seconds the provider wants before the next poll.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_after_secs: Option<u64>,
}

impl OrderSnapshot {
    pub fn new(status: OrderStatus) -> Self {
        Self {
            status,
            headline: None,
            subtitle: None,
            eta: None,
            eta_minutes: None,
            vendor: None,
            label: None,
            rider: None,
            home: None,
            store: None,
            route: Vec::new(),
            poll_after_secs: None,
        }
    }

    pub fn is_final(&self) -> bool {
        self.status.is_final()
    }

    /// Sets the ETA text and the minutes it names.
    pub fn with_eta(mut self, eta: Option<String>) -> Self {
        self.eta_minutes = eta.as_deref().and_then(eta_minutes);
        self.eta = eta;
        self
    }

    pub fn rider_position(&self) -> Option<LatLon> {
        self.rider.as_ref().and_then(|rider| rider.position)
    }

    /// An order on its way whose ETA is within `minutes` counts as arriving:
    /// most apps never send a distinct "arriving" state.
    pub fn promote_arriving(&mut self, minutes: u32) {
        if self.status == OrderStatus::PickedUp
            && self.eta_minutes.is_some_and(|eta| eta <= minutes)
        {
            self.status = OrderStatus::Arriving;
        }
    }

    /// The positions a map of this order would show (home, store, rider).
    pub fn positions(&self) -> impl Iterator<Item = LatLon> + '_ {
        [self.home, self.store, self.rider_position()]
            .into_iter()
            .flatten()
    }

    /// Whether there's anything to draw on a map.
    pub fn has_map(&self) -> bool {
        self.positions().next().is_some()
    }

    /// What the map shows, rounded, so an unchanged map isn't redrawn.
    pub fn map_key(&self) -> Option<String> {
        if !self.has_map() {
            return None;
        }
        let part = |point: Option<LatLon>| point.map(LatLon::key).unwrap_or_default();
        Some(format!(
            "h{};s{};r{}",
            part(self.home),
            part(self.store),
            part(self.rider_position())
        ))
    }
}

/// The minutes in an ETA line: "Arriving in 12 minutes" → 12, "in 1 min" →
/// 1. `None` when the line has no number before a "min".
pub fn eta_minutes(text: &str) -> Option<u32> {
    let text = text.to_lowercase();
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        // "12min", or "12" followed by "minutes".
        let digits: String = word.chars().take_while(char::is_ascii_digit).collect();
        if digits.is_empty() {
            continue;
        }
        let rest = &word[digits.len()..];
        let unit_follows = rest.starts_with("min")
            || (rest.is_empty() && words.peek().is_some_and(|next| next.starts_with("min")));
        if unit_follows {
            return digits.parse().ok();
        }
    }
    None
}

/// Something worth telling the user, found by [`events`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OrderEvent {
    StatusChanged { from: OrderStatus, to: OrderStatus },
    RiderAssigned,
    Delivered,
    Cancelled,
}

/// The events between the previous snapshot (`None` the first time) and the
/// current one. A pure function of its inputs.
pub fn events(previous: Option<&OrderSnapshot>, current: &OrderSnapshot) -> Vec<OrderEvent> {
    let mut events = Vec::new();

    let previous_status = previous.map(|snapshot| snapshot.status);
    if previous_status != Some(current.status) {
        if let Some(from) = previous_status {
            events.push(OrderEvent::StatusChanged {
                from,
                to: current.status,
            });
        }
        match current.status {
            OrderStatus::Delivered => events.push(OrderEvent::Delivered),
            OrderStatus::Cancelled => events.push(OrderEvent::Cancelled),
            _ => {}
        }
    }

    let had_rider = previous
        .and_then(|snapshot| snapshot.rider.as_ref())
        .is_some();
    if !had_rider && current.rider.is_some() && !current.is_final() {
        events.push(OrderEvent::RiderAssigned);
    }

    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_rider(status: OrderStatus) -> OrderSnapshot {
        OrderSnapshot {
            rider: Some(Rider {
                name: Some("Frank".to_string()),
                position: None,
            }),
            ..OrderSnapshot::new(status)
        }
    }

    #[test]
    fn no_events_without_a_change() {
        let snapshot = OrderSnapshot::new(OrderStatus::Preparing);
        assert!(events(Some(&snapshot), &snapshot).is_empty());
    }

    #[test]
    fn the_first_snapshot_is_not_a_status_change() {
        let snapshot = OrderSnapshot::new(OrderStatus::Preparing);
        assert!(events(None, &snapshot).is_empty());
    }

    #[test]
    fn a_status_change_is_reported_once() {
        let before = OrderSnapshot::new(OrderStatus::Preparing);
        let after = OrderSnapshot::new(OrderStatus::PickedUp);
        assert_eq!(
            events(Some(&before), &after),
            vec![OrderEvent::StatusChanged {
                from: OrderStatus::Preparing,
                to: OrderStatus::PickedUp,
            }]
        );
        assert!(events(Some(&after), &after).is_empty());
    }

    #[test]
    fn delivery_and_cancellation_are_their_own_events() {
        let before = OrderSnapshot::new(OrderStatus::Arriving);
        let delivered = OrderSnapshot::new(OrderStatus::Delivered);
        assert!(events(Some(&before), &delivered).contains(&OrderEvent::Delivered));

        let cancelled = OrderSnapshot::new(OrderStatus::Cancelled);
        assert!(events(Some(&before), &cancelled).contains(&OrderEvent::Cancelled));
    }

    #[test]
    fn a_rider_is_announced_once_when_assigned() {
        let before = OrderSnapshot::new(OrderStatus::Preparing);
        let after = with_rider(OrderStatus::PickedUp);
        assert!(events(Some(&before), &after).contains(&OrderEvent::RiderAssigned));
        assert!(!events(Some(&after), &after).contains(&OrderEvent::RiderAssigned));
    }

    #[test]
    fn a_rider_on_a_delivered_order_is_not_announced() {
        let before = OrderSnapshot::new(OrderStatus::Arriving);
        let delivered = with_rider(OrderStatus::Delivered);
        assert!(!events(Some(&before), &delivered).contains(&OrderEvent::RiderAssigned));
    }

    #[test]
    fn status_keywords_map_to_states() {
        for (text, expected) in [
            ("Order delivered", OrderStatus::Delivered),
            ("Order arrived in 20 minutes", OrderStatus::Delivered),
            ("Order cancelled", OrderStatus::Cancelled),
            ("Be ready to collect your order", OrderStatus::Arriving),
            ("Almost at your doorstep", OrderStatus::Arriving),
            ("Frank is at your location", OrderStatus::Arriving),
            ("Arriving in 5 mins", OrderStatus::Arriving),
            ("Order is on the way", OrderStatus::PickedUp),
            ("Order packed, waiting for rider", OrderStatus::Ready),
            ("Packing your order", OrderStatus::Preparing),
            ("Being prepared", OrderStatus::Preparing),
            ("Order is confirmed", OrderStatus::Placed),
            ("Something unusual", OrderStatus::Unknown),
        ] {
            assert_eq!(OrderStatus::from_keywords(text), expected, "{text}");
        }
    }

    #[test]
    fn status_ranks_follow_the_progression() {
        assert!(OrderStatus::Placed.rank() < OrderStatus::PickedUp.rank());
        assert!(OrderStatus::PickedUp.rank() < OrderStatus::Delivered.rank());
        assert!(OrderStatus::Delivered.is_final());
        assert!(OrderStatus::Cancelled.is_final());
        assert!(!OrderStatus::Arriving.is_final());
    }

    #[test]
    fn eta_minutes_are_read_from_the_line() {
        assert_eq!(eta_minutes("Arriving in 19 minutes"), Some(19));
        assert_eq!(eta_minutes("Arriving in \n1 minute"), Some(1));
        assert_eq!(eta_minutes("in 8min"), Some(8));
        assert_eq!(eta_minutes("Almost at your doorstep"), None);
        assert_eq!(eta_minutes("Order #12 soon"), None);
    }

    #[test]
    fn a_close_eta_promotes_an_order_on_its_way() {
        let mut snapshot = OrderSnapshot::new(OrderStatus::PickedUp)
            .with_eta(Some("Arriving in 4 minutes".to_string()));
        snapshot.promote_arriving(5);
        assert_eq!(snapshot.status, OrderStatus::Arriving);

        // Not before it's picked up, and not when the ETA is further out.
        let mut packing = OrderSnapshot::new(OrderStatus::Preparing)
            .with_eta(Some("Arriving in 4 minutes".to_string()));
        packing.promote_arriving(5);
        assert_eq!(packing.status, OrderStatus::Preparing);
        let mut far = OrderSnapshot::new(OrderStatus::PickedUp)
            .with_eta(Some("Arriving in 12 minutes".to_string()));
        far.promote_arriving(5);
        assert_eq!(far.status, OrderStatus::PickedUp);
    }

    #[test]
    fn unknown_positions_are_dropped_and_the_map_key_rounds() {
        assert!(LatLon::new(0.0, 0.0).is_none());
        assert!(LatLon::new(91.0, 0.0).is_none());
        let mut snapshot = OrderSnapshot::new(OrderStatus::PickedUp);
        assert!(!snapshot.has_map());
        assert!(snapshot.map_key().is_none());

        snapshot.home = LatLon::new(28.400_01, 77.0);
        let key = snapshot.map_key().unwrap();
        snapshot.home = LatLon::new(28.400_02, 77.0);
        assert_eq!(snapshot.map_key().unwrap(), key, "jitter keeps the key");
        snapshot.rider = Some(Rider {
            name: None,
            position: LatLon::new(28.41, 77.01),
        });
        assert_ne!(snapshot.map_key().unwrap(), key);
    }
}
