use sea_orm::entity::prelude::*;

/// An order being tracked from a delivery link: which provider and order, the
/// card showing it, and the last snapshot (so the poller can diff after a
/// restart). See `docs/plans/deliveries.md`.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "delivery_orders")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    /// The provider id (`zomato`, `blinkit`, `bistro`).
    pub provider: String,
    /// The [`OrderRef`](crate::modules::deliveries::model::OrderRef), as JSON.
    pub order_ref: String,
    pub chat_id: i64,
    /// The card's message, once sent.
    pub message_id: Option<i32>,
    /// Whether the card is a map photo (edited with a new map and caption)
    /// rather than a text message.
    pub card_is_photo: bool,
    /// The positions the card's map was drawn from, to skip redrawing it.
    pub map_key: Option<String>,
    /// When the card's map was last redrawn, to throttle redraws.
    pub map_updated_at: Option<DateTimeUtc>,
    /// The rider's live location message, while it's being shared.
    pub location_message_id: Option<i32>,
    /// The Telegram user who asked to track it.
    pub requested_by: i64,
    /// The last known status, as its serialized name, for listing.
    pub status: Option<String>,
    /// The last [`OrderSnapshot`](crate::modules::deliveries::model), as JSON.
    pub snapshot: Option<String>,
    /// When the poller should next fetch this order.
    pub next_poll_at: DateTimeUtc,
    pub created_at: DateTimeUtc,
    /// When tracking ended (delivered, cancelled, stopped or timed out).
    pub finished_at: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
