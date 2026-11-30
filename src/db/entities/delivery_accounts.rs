use sea_orm::entity::prelude::*;

/// A logged-in account for one delivery provider. The tokens and the session
/// let the bot call the app's API as the owner; the database is sensitive
/// because of them (see the README). One row per provider.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "delivery_accounts")]
pub struct Model {
    /// The provider id, e.g. `blinkit`.
    #[sea_orm(primary_key, auto_increment = false)]
    pub provider: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// The app-install id the API expects with the token.
    pub device_uuid: String,
    /// The browser session (request headers, including the cookie), as a JSON
    /// object, for providers fetched through their web app.
    pub session: Option<String>,
    /// When the access token expires, when the provider says.
    pub expires_at: Option<DateTimeUtc>,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
