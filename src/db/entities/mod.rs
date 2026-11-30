//! SeaORM entities, one module per table.
//!
//! These can be regenerated from a migrated database with
//! `sea-orm-cli generate entity -o src/db/entities`, but are kept hand-written
//! for now so that doc comments survive.

pub mod active_trips;
pub mod chats_info;
pub mod delivery_accounts;
pub mod delivery_orders;
pub mod drafts;
pub mod entries;
pub mod entry_history;
pub mod entry_payers;
pub mod entry_shares;
pub mod media_sessions;
pub mod prelude;
pub mod splitwise_exports;
pub mod splitwise_links;
pub mod splitwise_members;
pub mod splitwise_users;
pub mod trip_members;
pub mod trip_rates;
pub mod trips;
pub mod users_info;
