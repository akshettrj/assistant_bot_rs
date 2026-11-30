//! Database migrations of the assistant.
//!
//! New migrations are generated with
//! `sea-orm-cli migrate generate <name>` (from the workspace root) and must be
//! registered in [`Migrator::migrations`], in order.

pub use sea_orm_migration::prelude::*;

mod m20240914_000001_create_users_info;
mod m20260926_000001_create_settings;
mod m20260927_000001_create_chats_info;
mod m20260927_000002_create_trips;
mod m20260928_000001_add_entry_claims;
mod m20260928_000002_add_member_nicknames;
mod m20261013_000001_create_splitwise;
mod m20261025_000001_settings_actor_text;
mod m20261029_000001_create_panel_tokens;
mod m20261122_000001_create_media_sessions;
mod m20261130_000001_create_deliveries;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20240914_000001_create_users_info::Migration),
            Box::new(m20260926_000001_create_settings::Migration),
            Box::new(m20260927_000001_create_chats_info::Migration),
            Box::new(m20260927_000002_create_trips::Migration),
            Box::new(m20260928_000001_add_entry_claims::Migration),
            Box::new(m20260928_000002_add_member_nicknames::Migration),
            Box::new(m20261013_000001_create_splitwise::Migration),
            Box::new(m20261025_000001_settings_actor_text::Migration),
            Box::new(m20261029_000001_create_panel_tokens::Migration),
            Box::new(m20261122_000001_create_media_sessions::Migration),
            Box::new(m20261130_000001_create_deliveries::Migration),
        ]
    }
}
