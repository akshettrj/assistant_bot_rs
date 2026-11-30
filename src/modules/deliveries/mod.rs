//! `/track`: follow food and grocery delivery orders (Zomato, Blinkit, Bistro)
//! with a live card per order: status, ETA, a map of the store, the rider and
//! home, and the rider's live location on request. See
//! `docs/plans/deliveries.md`.
//!
//! Layers:
//! - [`model`] — the provider-agnostic order, snapshot and event diff;
//! - [`links`] — recognising tracking links;
//! - [`provider`] — the [`Provider`](provider::Provider) trait and registry;
//! - [`zomato`], [`blinkit`] — the providers (Blinkit also serves Bistro);
//! - [`session`], [`curl`], [`web`] — a browser session, reading one from a
//!   pasted "Copy as cURL", and calling a web app as that browser;
//! - [`polyline`] — decoding a provider's encoded road route;
//! - [`card`], [`map`] — the order card's text, buttons and map image;
//! - [`poll`] — the poller, posting cards and the rider's live location;
//! - [`commands`] — `/track` and `/deliveries`;
//! - [`settings`] — `[modules.deliveries]`.
//!
//! Fetching uses the apps' own APIs with the owner's login, which is against
//! their terms; the module stays idle until an account is added, and tracking
//! is gentle (the providers' own polling intervals, clamped).

pub mod blinkit;
pub mod card;
mod commands;
pub mod curl;
pub mod links;
pub mod map;
pub mod model;
mod poll;
pub mod polyline;
pub mod provider;
pub mod session;
pub mod settings;
pub mod web;
pub mod zomato;

use std::sync::{Arc, Mutex};

use teloxide::{prelude::*, utils::command::BotCommands};

use self::{
    map::{HttpTiles, TileSource},
    provider::{Account, Provider, Providers},
    session::WebSession,
    settings::{DeliveriesSettings, RUNTIME_SETTINGS},
};
use crate::{
    access::AccessPolicy,
    bot::AssistantBot,
    config::Secret,
    context::AppContext,
    db::repositories::deliveries as repo,
    modules::{Module, ModuleInfo, UpdateHandler},
    settings::{ModuleSettings, SnapshotExt},
};

pub const ID: &str = "deliveries";

#[derive(BotCommands, Clone, Debug)]
#[command(rename_rule = "lowercase")]
enum Command {
    #[command(description = "follow a delivery order (/track help)")]
    Track(String),
    #[command(description = "manage delivery provider logins")]
    Deliveries(String),
}

/// What the module keeps between updates: the providers (rebuilt when the
/// settings change, so their HTTP clients are reused) and the map tiles
/// (whose cache is worth keeping).
#[derive(Default)]
pub struct DeliveriesState {
    providers: Mutex<Option<(DeliveriesSettings, Providers)>>,
    tiles: Mutex<Option<Arc<HttpTiles>>>,
}

impl DeliveriesState {
    /// The providers for `settings`.
    fn providers(&self, settings: &DeliveriesSettings) -> Providers {
        let mut cached = self.providers.lock().unwrap_or_else(|e| e.into_inner());
        match cached.as_ref() {
            Some((built_for, providers)) if built_for == settings => providers.clone(),
            _ => {
                let providers = build_providers(settings);
                *cached = Some((settings.clone(), providers.clone()));
                providers
            }
        }
    }

    /// The tile source for `template`.
    fn tiles(&self, template: &str) -> Arc<dyn TileSource> {
        let mut cached = self.tiles.lock().unwrap_or_else(|e| e.into_inner());
        match cached.as_ref() {
            Some(tiles) if tiles.template() == template => Arc::clone(tiles) as Arc<dyn TileSource>,
            _ => {
                let tiles = Arc::new(HttpTiles::new(template));
                *cached = Some(Arc::clone(&tiles));
                tiles
            }
        }
    }
}

/// The configured providers, each with its own HTTP client.
fn build_providers(settings: &DeliveriesSettings) -> Providers {
    Providers::new(vec![
        Arc::new(zomato::ZomatoProvider::new(settings.zomato())) as Arc<dyn Provider>,
        Arc::new(blinkit::BlinkitProvider::blinkit(settings.blinkit())),
        Arc::new(blinkit::BlinkitProvider::bistro(settings.bistro())),
    ])
}

/// Everything one handler or poll needs, resolved once.
struct Env<'a> {
    ctx: &'a AppContext,
    bot: &'a AssistantBot,
    state: &'a DeliveriesState,
    settings: DeliveriesSettings,
    providers: Providers,
}

impl<'a> Env<'a> {
    fn new(ctx: &'a AppContext, bot: &'a AssistantBot, state: &'a DeliveriesState) -> Self {
        let settings = ctx
            .settings
            .current()
            .module_settings::<DeliveriesSettings>(ID)
            .cloned()
            .unwrap_or_default();
        let providers = state.providers(&settings);
        Self {
            ctx,
            bot,
            state,
            settings,
            providers,
        }
    }

    /// The stored login for `provider`.
    async fn account(&self, provider: &str) -> anyhow::Result<Option<Account>> {
        Ok(repo::find_account(&self.ctx.db, provider)
            .await?
            .map(|row| Account {
                provider: row.provider,
                access_token: Secret::new(row.access_token),
                refresh_token: row.refresh_token.map(Secret::new),
                device_uuid: row.device_uuid,
                session: row.session.as_deref().and_then(WebSession::from_json),
                expires_at: row.expires_at,
            }))
    }

    /// Stores a session the provider refreshed (new cookies).
    async fn save_session(&self, provider: &str, session: Option<WebSession>) {
        let Some(session) = session else {
            return;
        };
        if let Err(error) = repo::update_session(
            &self.ctx.db,
            provider,
            &session.to_json(),
            chrono::Utc::now(),
        )
        .await
        {
            tracing::warn!(%error, provider, "couldn't store a refreshed session");
        }
    }

    /// The display name of `provider`, or the id when it isn't configured.
    fn provider_name(&self, provider: &str) -> String {
        self.providers
            .get(provider)
            .map_or_else(|| provider.to_string(), |p| p.display_name().to_string())
    }
}

pub struct DeliveriesModule {
    state: Arc<DeliveriesState>,
}

impl DeliveriesModule {
    pub fn new() -> Self {
        Self {
            state: Arc::default(),
        }
    }
}

impl Default for DeliveriesModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for DeliveriesModule {
    fn info(&self) -> ModuleInfo {
        ModuleInfo {
            id: ID,
            name: "Deliveries",
            description: "Follow food and grocery delivery orders, with a live map",
            access: AccessPolicy::Restricted,
        }
    }

    fn commands(&self) -> Vec<teloxide::types::BotCommand> {
        Command::bot_commands()
    }

    fn settings(&self) -> Option<ModuleSettings> {
        Some(ModuleSettings::of::<DeliveriesSettings>(RUNTIME_SETTINGS))
    }

    fn background(
        &self,
        bot: AssistantBot,
        ctx: Arc<AppContext>,
    ) -> Option<futures::future::BoxFuture<'static, ()>> {
        Some(Box::pin(poll::run_poller(
            bot,
            ctx,
            Arc::clone(&self.state),
        )))
    }

    fn handler(&self) -> UpdateHandler {
        let state = Arc::clone(&self.state);
        dptree::entry()
            .map(move || Arc::clone(&state))
            .branch(
                Update::filter_message()
                    .filter_command::<Command>()
                    .endpoint(commands::handle_command),
            )
            .branch(
                Update::filter_message()
                    .filter(|msg: Message| commands::is_login_file(&msg))
                    .endpoint(commands::handle_login_file),
            )
            .branch(
                Update::filter_message()
                    .filter(|msg: Message| !commands::linked_orders(&msg).is_empty())
                    .endpoint(commands::handle_link_message),
            )
            .branch(
                Update::filter_callback_query()
                    .filter(|query: CallbackQuery| {
                        query
                            .data
                            .as_deref()
                            .is_some_and(|data| data.starts_with(card::CALLBACK_PREFIX))
                    })
                    .endpoint(commands::handle_button),
            )
    }
}

/// A real login checked against its provider with the bot's own client, to
/// tell a refused login from a blocked client or IP:
/// `DELIVERIES_PROVIDER=zomato DELIVERIES_LOGIN_CURL=<file> cargo test --lib
/// live_login -- --ignored --nocapture`. With `DELIVERIES_ORDER=<id>`, it
/// also fetches that order.
#[cfg(test)]
mod live {
    use super::*;
    use crate::modules::deliveries::model::OrderRef;

    #[tokio::test]
    #[ignore = "calls a provider with a real login"]
    async fn live_login() {
        let id = std::env::var("DELIVERIES_PROVIDER").unwrap_or_else(|_| links::BLINKIT.into());
        let path = std::env::var("DELIVERIES_LOGIN_CURL").expect("set DELIVERIES_LOGIN_CURL");
        let command = std::fs::read_to_string(path).expect("the cURL file reads");
        let request = curl::parse(&command).expect("the cURL parses");
        let provider = build_providers(&DeliveriesSettings::default())
            .get(&id)
            .expect("a known provider");
        let account = provider
            .account_from_session(request.session)
            .expect("the session has a login");
        match provider.discover(&account).await {
            Ok(found) => println!("ok: {} order(s) in progress", found.value.len()),
            Err(error) => panic!("refused: {error:?}"),
        }
        if let Ok(order) = std::env::var("DELIVERIES_ORDER") {
            let fetched = provider
                .fetch(&OrderRef::new(id, order), &account)
                .await
                .expect("the order fetches");
            let snapshot = fetched.value;
            println!(
                "order: {:?} · {:?} · {:?} · rider={} route={} points",
                snapshot.status,
                snapshot.headline,
                snapshot.eta,
                snapshot.rider_position().is_some(),
                snapshot.route.len()
            );
        }
    }
}

/// Renders the card's map and caption for a saved Zomato tracking response,
/// with the real tile server:
/// `DELIVERIES_MAP_PAGE=<response.json> DELIVERIES_MAP_OUT=<out.png> cargo
/// test --lib render_sample_map -- --ignored --nocapture`.
#[cfg(test)]
mod sample {
    use super::*;

    #[tokio::test]
    #[ignore = "fetches map tiles"]
    async fn render_sample_map() {
        let page = std::env::var("DELIVERIES_MAP_PAGE").expect("set DELIVERIES_MAP_PAGE");
        let out = std::env::var("DELIVERIES_MAP_OUT").expect("set DELIVERIES_MAP_OUT");
        let page: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(page).expect("the page reads"))
                .expect("the page parses");
        let snapshot = zomato::parse::track(&page).expect("a tracking page");
        let tiles = HttpTiles::new(settings::OSM_TILES);
        let png = map::render(&tiles, &snapshot)
            .await
            .expect("the map renders");
        std::fs::write(&out, png).expect("the map saves");
        println!("{}", card::caption("Zomato", &snapshot));
    }
}
