use sea_orm::entity::prelude::*;

/// A media panel: the file being worked on and its recipe. Stored so that
/// the panel's buttons, which only carry the session's id, survive restarts.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "media_sessions")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i32,
    pub chat_id: i64,
    /// The panel's message, once sent.
    pub message_id: Option<i32>,
    /// The Telegram user who opened it.
    pub owner_id: i64,
    /// The session's state, as JSON.
    pub json: String,
    pub created_at: DateTimeUtc,
    pub expires_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
