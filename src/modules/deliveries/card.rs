//! The order card shown in Telegram: its text (or a map photo's caption) and
//! buttons, built from an [`OrderSnapshot`]. Pure, so it is unit-tested.

use teloxide::{
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
    utils::html::escape,
};

use super::{
    map,
    model::{OrderSnapshot, OrderStatus},
};

/// Callback-data prefix for the card's buttons: `dlv:<action>:<id>`.
pub const CALLBACK_PREFIX: &str = "dlv:";

/// The steps shown on the card's timeline, in order.
const TIMELINE: &[OrderStatus] = &[
    OrderStatus::Placed,
    OrderStatus::Preparing,
    OrderStatus::PickedUp,
    OrderStatus::Delivered,
];

/// A button action, encoded into callback data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Refresh,
    /// Start or stop sharing the rider's live location.
    Rider,
    Stop,
}

impl Button {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Refresh => "refresh",
            Self::Rider => "rider",
            Self::Stop => "stop",
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "refresh" => Some(Self::Refresh),
            "rider" => Some(Self::Rider),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    fn callback(self, order_id: i32) -> String {
        format!("{CALLBACK_PREFIX}{}:{order_id}", self.tag())
    }
}

/// Parses a button press: `dlv:<action>:<id>` into the action and order id.
pub fn parse_callback(data: &str) -> Option<(Button, i32)> {
    let rest = data.strip_prefix(CALLBACK_PREFIX)?;
    let (tag, id) = rest.split_once(':')?;
    Some((Button::from_tag(tag)?, id.parse().ok()?))
}

fn status_emoji(status: OrderStatus) -> &'static str {
    match status {
        OrderStatus::Delivered => "✅",
        OrderStatus::Cancelled => "❌",
        OrderStatus::Arriving | OrderStatus::PickedUp => "🛵",
        OrderStatus::Unknown => "⏳",
        _ => "🧑‍🍳",
    }
}

/// The card's text, as Telegram HTML. `provider` is the app's name.
pub fn text(provider: &str, snapshot: &OrderSnapshot) -> String {
    let mut lines = Vec::new();

    let mut headline = format!("{} ", status_emoji(snapshot.status));
    headline.push_str(&escape(snapshot.vendor.as_deref().unwrap_or(provider)));
    headline.push_str(" · ");
    match &snapshot.headline {
        Some(text) => headline.push_str(&escape(text)),
        None => headline.push_str(snapshot.status.label()),
    }
    lines.push(format!("<b>{headline}</b>"));

    if let Some(eta) = snapshot.eta.as_ref().filter(|_| !snapshot.is_final()) {
        lines.push(format!("⏱ {}", escape(eta)));
    }
    if let Some(subtitle) = &snapshot.subtitle {
        lines.push(escape(subtitle));
    }
    if let Some(name) = snapshot
        .rider
        .as_ref()
        .and_then(|rider| rider.name.as_ref())
    {
        lines.push(format!("🧍 {}", escape(name)));
    }
    if !snapshot.status.is_final() || snapshot.status == OrderStatus::Delivered {
        lines.push(timeline(snapshot.status));
    }
    if let Some(label) = &snapshot.label {
        lines.push(format!("<code>{}</code>", escape(label)));
    }

    lines.join("\n")
}

/// The caption under the card's map: the text plus the map's credit.
pub fn caption(provider: &str, snapshot: &OrderSnapshot) -> String {
    format!("{}\n<i>{}</i>", text(provider, snapshot), map::ATTRIBUTION)
}

/// `✓ Placed · ✓ Preparing · ◻ Picked up · ◻ Delivered`.
fn timeline(status: OrderStatus) -> String {
    TIMELINE
        .iter()
        .map(|step| {
            let mark = if status.rank() >= step.rank() {
                "✓"
            } else {
                "◻"
            };
            format!("{mark} {}", step.label())
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The card's buttons; none once the order is final. `sharing` is whether
/// the rider's live location is being shared.
pub fn keyboard(order_id: i32, snapshot: &OrderSnapshot, sharing: bool) -> InlineKeyboardMarkup {
    if snapshot.is_final() {
        return InlineKeyboardMarkup::new(Vec::<Vec<_>>::new());
    }
    let button = |label: &str, action: Button| {
        InlineKeyboardButton::callback(label.to_string(), action.callback(order_id))
    };
    let mut row = vec![button("🔄 Refresh", Button::Refresh)];
    if sharing {
        row.push(button("📍 Stop live", Button::Rider));
    } else if snapshot.rider_position().is_some() {
        row.push(button("📍 Live rider", Button::Rider));
    }
    row.push(button("🛑 Stop", Button::Stop));
    InlineKeyboardMarkup::new(vec![row])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::deliveries::model::{LatLon, Rider};

    fn labels(keyboard: &InlineKeyboardMarkup) -> Vec<&str> {
        keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|button| button.text.as_str())
            .collect()
    }

    #[test]
    fn callbacks_round_trip() {
        for button in [Button::Refresh, Button::Rider, Button::Stop] {
            let data = button.callback(42);
            assert!(data.len() <= 64);
            assert_eq!(parse_callback(&data), Some((button, 42)));
        }
        assert_eq!(parse_callback("other:refresh:1"), None);
    }

    #[test]
    fn a_live_card_has_a_refresh_and_a_stop() {
        let snapshot = OrderSnapshot {
            headline: Some("Packing your order".to_string()),
            label: Some("#ORD1".to_string()),
            ..OrderSnapshot::new(OrderStatus::Preparing)
        }
        .with_eta(Some("Arriving in 13 minutes".to_string()));
        let text = text("Blinkit", &snapshot);
        assert!(text.contains("Blinkit · Packing your order"));
        assert!(text.contains("Arriving in 13 minutes"));
        assert!(text.contains("#ORD1"));
        let keyboard = keyboard(1, &snapshot, false);
        assert_eq!(labels(&keyboard), ["🔄 Refresh", "🛑 Stop"]);
    }

    #[test]
    fn a_rider_with_a_position_offers_their_live_location() {
        let snapshot = OrderSnapshot {
            rider: Some(Rider {
                name: Some("Frank".to_string()),
                position: LatLon::new(28.4, 77.0),
            }),
            ..OrderSnapshot::new(OrderStatus::PickedUp)
        };
        assert!(labels(&keyboard(1, &snapshot, false)).contains(&"📍 Live rider"));
        assert!(labels(&keyboard(1, &snapshot, true)).contains(&"📍 Stop live"));
        assert!(text("Blinkit", &snapshot).contains("Frank"));
    }

    #[test]
    fn the_caption_credits_the_map() {
        let snapshot = OrderSnapshot::new(OrderStatus::PickedUp);
        assert!(caption("Blinkit", &snapshot).contains("OpenStreetMap"));
    }

    #[test]
    fn a_final_order_has_no_buttons_or_eta() {
        let snapshot = OrderSnapshot::new(OrderStatus::Delivered)
            .with_eta(Some("Arriving in 1 minute".to_string()));
        assert!(keyboard(1, &snapshot, false).inline_keyboard.is_empty());
        let text = text("Blinkit", &snapshot);
        assert!(text.contains("Delivered"));
        assert!(!text.contains("Arriving"));
    }
}
