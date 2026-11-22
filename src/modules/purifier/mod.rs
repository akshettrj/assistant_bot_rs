//! `/air`: control air purifiers (Philips Wi-Fi ones, such as the AC0950)
//! over the LAN, with text commands and a live control panel; see
//! `docs/plans/purifier.md`.
//!
//! Layers:
//! - [`command`] — the `/air` grammar, also used by the panel's buttons;
//! - [`model`] — device-agnostic state, changes and capabilities;
//! - [`keymap`] — what each model's keys mean;
//! - [`driver`] — the [`PurifierDriver`] interface and the per-purifier pool;
//! - [`philips`] — the local encrypted CoAP protocol;
//! - [`panel`] — the control panel and its pickers;
//! - [`live`] — when pushed states are shown on the posted panels;
//! - [`settings`] — `[modules.purifier]`.

pub mod command;
pub mod driver;
pub mod keymap;
pub mod live;
pub mod model;
pub mod panel;
pub mod philips;
pub mod settings;

use std::{collections::HashMap, sync::Arc, time::Duration};

use futures::{StreamExt, future::BoxFuture};
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{InlineKeyboardMarkup, ParseMode, ReplyParameters},
    utils::{
        command::BotCommands,
        html::{code_block, escape},
    },
};

use self::{
    command::{Action, Request, USAGE},
    driver::{DriverFactory, DriverPool, PhilipsPurifier, PurifierDriver, PurifierError},
    live::Throttle,
    model::{Capabilities, PurifierChange, PurifierState},
    philips::Reported,
    settings::{DeviceConfig, PurifierSettings, RUNTIME_SETTINGS},
};
use crate::{
    access::AccessPolicy,
    bot::{AssistantBot, MAX_MESSAGE_CHARS, truncate_chars},
    context::AppContext,
    devices::{TaskGuard, live::Panels},
    modules::{HandlerResult, Module, ModuleInfo, UpdateHandler},
    settings::{ModuleSettings, SnapshotExt},
};

pub const ID: &str = "purifier";

/// Keys that change on nearly every report, hidden by `air watch`.
const NOISY_KEYS: &[&str] = &["Runtime", "free_memory", "rssi"];

/// How often the watchers follow configuration changes.
const WATCHER_TICK: Duration = Duration::from_secs(30);

/// Telegram's limit for a button's answer.
const MAX_TOAST_CHARS: usize = 200;

#[derive(BotCommands, Clone, Debug, PartialEq, Eq)]
#[command(rename_rule = "lowercase")]
enum Command {
    #[command(description = "control the air purifiers (/air help)")]
    Air(String),
}

pub struct PurifierModule {
    purifiers: Arc<Purifiers>,
}

impl PurifierModule {
    /// Controls Philips purifiers over the LAN.
    pub fn new() -> Self {
        Self::with_factory(philips_factory())
    }

    /// Uses `factory` to reach the purifiers (e.g. fakes in tests).
    pub fn with_factory(factory: DriverFactory) -> Self {
        Self {
            purifiers: Arc::new(Purifiers::new(factory)),
        }
    }
}

impl Default for PurifierModule {
    fn default() -> Self {
        Self::new()
    }
}

fn philips_factory() -> DriverFactory {
    Arc::new(|config| Arc::new(PhilipsPurifier::new(config)) as Arc<dyn PurifierDriver>)
}

impl Module for PurifierModule {
    fn info(&self) -> ModuleInfo {
        ModuleInfo {
            id: ID,
            name: "Air purifiers",
            description: "Air purifiers: power, presets, display, timer and the air quality",
            access: AccessPolicy::Restricted,
        }
    }

    fn commands(&self) -> Vec<teloxide::types::BotCommand> {
        Command::bot_commands()
    }

    fn settings(&self) -> Option<ModuleSettings> {
        Some(ModuleSettings::of::<PurifierSettings>(RUNTIME_SETTINGS))
    }

    fn background(
        &self,
        bot: AssistantBot,
        ctx: Arc<AppContext>,
    ) -> Option<BoxFuture<'static, ()>> {
        Some(Box::pin(
            Arc::clone(&self.purifiers).watch_purifiers(bot, ctx),
        ))
    }

    fn handler(&self) -> UpdateHandler {
        let on_command = Arc::clone(&self.purifiers);
        let on_button = Arc::clone(&self.purifiers);

        dptree::entry()
            .branch(
                Update::filter_message()
                    .filter_command::<Command>()
                    .endpoint(move |bot, msg, command, ctx| {
                        handle_command(Arc::clone(&on_command), bot, msg, command, ctx)
                    }),
            )
            .branch(
                Update::filter_callback_query()
                    .filter(|query: CallbackQuery| {
                        query
                            .data
                            .as_deref()
                            .is_some_and(|data| data.starts_with(panel::CALLBACK_PREFIX))
                    })
                    .endpoint(move |bot, query, ctx| {
                        handle_button(Arc::clone(&on_button), bot, query, ctx)
                    }),
            )
    }
}

/// What to show after running a request.
#[derive(Debug)]
struct Reply {
    /// HTML, for Telegram.
    text: String,
    /// The same as plain text, for the CLI and button answers.
    plain: String,
    keyboard: Option<InlineKeyboardMarkup>,
    failed: bool,
    /// The purifier, when the reply is its control panel.
    panel_of: Option<String>,
}

impl Reply {
    fn message(plain: String) -> Self {
        Self {
            text: escape(&plain),
            plain,
            keyboard: None,
            failed: false,
            panel_of: None,
        }
    }

    fn error(problem: String) -> Self {
        Self {
            failed: true,
            ..Self::message(format!("❌ {problem}"))
        }
    }

    fn panel(
        purifier: &str,
        state: Result<PurifierState, PurifierError>,
        capabilities: Option<&Capabilities>,
    ) -> Self {
        Self {
            plain: match &state {
                Ok(state) => format!("{purifier}: {}", state.describe()),
                Err(error) => format!("{purifier}: {error}"),
            },
            text: panel::text(purifier, &state),
            keyboard: Some(panel::keyboard(purifier, &state, capabilities)),
            failed: state.is_err(),
            panel_of: Some(purifier.to_string()),
        }
    }

    /// The keys as reported, in a code block.
    fn raw(purifier: &str, reported: &Reported) -> Self {
        let json = serde_json::to_string_pretty(reported).unwrap_or_default();
        let text = truncate_chars(json.clone(), MAX_MESSAGE_CHARS - 100);
        Self {
            text: format!("{}\n{}", escape(purifier), code_block(&text)),
            plain: json,
            ..Self::message(String::new())
        }
    }

    /// A short answer for a button press: the first line.
    fn toast(&self) -> String {
        let first = self.plain.lines().next().unwrap_or_default();
        truncate_chars(first.to_string(), MAX_TOAST_CHARS)
    }
}

/// The module's state: the drivers and the live panels.
struct Purifiers {
    pool: DriverPool,
    panels: Panels,
}

impl Purifiers {
    fn new(factory: DriverFactory) -> Self {
        Self {
            pool: DriverPool::new(factory),
            panels: Panels::default(),
        }
    }

    /// Runs `request`; `bot` refreshes the live panels (`None` outside
    /// Telegram).
    async fn run(&self, ctx: &AppContext, bot: Option<&AssistantBot>, request: Request) -> Reply {
        let settings = current_settings(ctx);
        match request.action {
            Action::Help => return Reply::message(USAGE.to_string()),
            Action::List => return Reply::message(list(&settings)),
            _ => {}
        }
        let (name, config) = match settings.device(request.purifier.as_deref()) {
            Ok(device) => device,
            Err(problem) => return Reply::error(problem),
        };
        let driver = self.pool.get(name, config).await;

        let reply = match request.action {
            Action::Help | Action::List => unreachable!("answered above"),
            Action::Panel | Action::Status => {
                panel(name, driver.as_ref(), driver.state().await).await
            }
            Action::Info => match driver.state().await {
                Ok(state) => Reply::message(info(name, &state)),
                Err(error) => Reply::error(error.to_string()),
            },
            Action::Raw => match driver.raw().await {
                Ok(reported) => Reply::raw(name, &reported),
                Err(error) => Reply::error(error.to_string()),
            },
            Action::Toggle => match driver.state().await {
                Ok(state) => {
                    let change = PurifierChange {
                        on: Some(!state.on),
                        ..Default::default()
                    };
                    apply(name, driver.as_ref(), change).await
                }
                Err(error) => Reply::panel(name, Err(error), None),
            },
            Action::Change(change) => apply(name, driver.as_ref(), change).await,
            Action::DisplayPicker | Action::TimerPicker => {
                picker(name, driver.as_ref(), &request.action).await
            }
        };

        if let (Some(bot), Some(purifier), Some(keyboard)) = (bot, &reply.panel_of, &reply.keyboard)
        {
            self.panels
                .refresh(bot, purifier, &reply.text, keyboard)
                .await;
        }
        reply
    }

    /// Keeps a watcher per configured purifier while the module is enabled,
    /// following config changes. The watchers keep the purifiers' connections
    /// (and so their observations) alive.
    async fn watch_purifiers(self: Arc<Self>, bot: AssistantBot, ctx: Arc<AppContext>) {
        let mut watchers: HashMap<String, (DeviceConfig, TaskGuard)> = HashMap::new();
        let mut tick = tokio::time::interval(WATCHER_TICK);

        loop {
            tick.tick().await;
            let settings = current_settings(&ctx);
            let enabled = ctx.settings.current().is_enabled(ID);

            watchers.retain(|name, (config, guard)| {
                enabled && settings.devices().get(name) == Some(config) && !guard.0.is_finished()
            });
            if !enabled {
                continue;
            }

            for (name, config) in settings.devices() {
                if watchers.contains_key(name) {
                    continue;
                }
                let driver = self.pool.get(name, config).await;
                let task = tokio::spawn(Arc::clone(&self).watch_purifier(
                    bot.clone(),
                    name.clone(),
                    driver,
                ));
                watchers.insert(
                    name.clone(),
                    (config.clone(), TaskGuard(task.abort_handle())),
                );
            }
        }
    }

    /// Shows what `purifier` pushes on its posted panels, throttled.
    async fn watch_purifier(
        self: Arc<Self>,
        bot: AssistantBot,
        purifier: String,
        driver: Arc<dyn PurifierDriver>,
    ) {
        tracing::debug!(purifier, "watching the purifier");
        let mut states = driver.watch();
        let mut throttle = Throttle::default();
        let mut capabilities = None;
        while let Some(state) = states.next().await {
            if !throttle.should_show(&state, std::time::Instant::now()) {
                continue;
            }
            if capabilities.is_none() {
                capabilities = driver.capabilities().await.ok();
            }
            let state = Ok(state);
            let text = panel::text(&purifier, &state);
            let keyboard = panel::keyboard(&purifier, &state, capabilities.as_ref());
            self.panels.refresh(&bot, &purifier, &text, &keyboard).await;
        }
    }
}

/// The panel of `purifier` in `state`.
async fn panel(
    purifier: &str,
    driver: &dyn PurifierDriver,
    state: Result<PurifierState, PurifierError>,
) -> Reply {
    if let Err(error) = &state {
        tracing::warn!(purifier, %error, "purifier request failed");
    }
    // Only asked when the purifier answered: it would wait again otherwise.
    let capabilities = match &state {
        Ok(_) => driver.capabilities().await.ok(),
        Err(_) => None,
    };
    Reply::panel(purifier, state, capabilities.as_ref())
}

async fn apply(purifier: &str, driver: &dyn PurifierDriver, change: PurifierChange) -> Reply {
    match driver.apply(change).await {
        Ok(state) => panel(purifier, driver, Ok(state)).await,
        // A change it can't make leaves the panel as it is.
        Err(error @ (PurifierError::Unsupported(_) | PurifierError::Refused(_))) => {
            Reply::error(error.to_string())
        }
        Err(error) => panel(purifier, driver, Err(error)).await,
    }
}

/// The display's or the timer's choices, in place of the panel's buttons.
async fn picker(purifier: &str, driver: &dyn PurifierDriver, action: &Action) -> Reply {
    let state = driver.state().await;
    let capabilities = match &state {
        Ok(_) => driver.capabilities().await,
        Err(error) => Err(error.clone()),
    };
    let (state, capabilities) = match (state, capabilities) {
        (Ok(state), Ok(capabilities)) => (state, capabilities),
        (Err(error), _) | (_, Err(error)) => return Reply::panel(purifier, Err(error), None),
    };
    let (keyboard, question) = match action {
        Action::TimerPicker => (
            panel::timer_picker(purifier, &state, &capabilities),
            "Pick a timer:",
        ),
        _ => (
            panel::display_picker(purifier, &state, &capabilities),
            "Pick the display's light:",
        ),
    };
    Reply {
        text: format!(
            "{}\n\n{}",
            panel::text(purifier, &Ok(state)),
            escape(question)
        ),
        plain: question.to_string(),
        keyboard: Some(keyboard),
        failed: false,
        panel_of: None,
    }
}

/// The model, firmware and filters, in full.
fn info(purifier: &str, state: &PurifierState) -> String {
    let device = &state.info;
    let mut lines = vec![format!(
        "{purifier}: {}{}",
        device.model.as_deref().unwrap_or("unknown model"),
        device
            .name
            .as_deref()
            .map(|name| format!(" “{name}”"))
            .unwrap_or_default()
    )];
    if let Some(firmware) = &device.firmware {
        lines.push(format!("firmware {firmware}"));
    }
    lines.extend(state.filters_text());
    lines.push(state.describe());
    lines.join("\n")
}

fn list(settings: &PurifierSettings) -> String {
    let default = settings.default_device();
    let purifiers: Vec<_> = settings
        .devices()
        .iter()
        .map(|(name, device)| {
            let marker = if Some(name.as_str()) == default {
                " (default)"
            } else {
                ""
            };
            format!("• {name}{marker} — {}", device.address)
        })
        .collect();
    if purifiers.is_empty() {
        "No purifiers are configured; add them under [modules.purifier.devices].".to_string()
    } else {
        format!("Purifiers:\n{}", purifiers.join("\n"))
    }
}

fn current_settings(ctx: &AppContext) -> PurifierSettings {
    ctx.settings
        .current()
        .module_settings::<PurifierSettings>(ID)
        .cloned()
        .unwrap_or_default()
}

async fn handle_command(
    purifiers: Arc<Purifiers>,
    bot: AssistantBot,
    msg: Message,
    command: Command,
    ctx: Arc<AppContext>,
) -> HandlerResult {
    let Command::Air(args) = command;
    let reply = match command::parse(&args, &current_settings(&ctx)) {
        Ok(request) => purifiers.run(&ctx, Some(&bot), request).await,
        Err(problem) => Reply::error(format!("{problem}\n\n{USAGE}")),
    };

    let mut request = bot
        .send_message(msg.chat.id, &reply.text)
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(msg.id).allow_sending_without_reply());
    if let Some(keyboard) = reply.keyboard {
        request = request.reply_markup(keyboard);
    }
    let sent = request.await?;

    if let Some(purifier) = &reply.panel_of {
        purifiers
            .panels
            .track(purifier, sent.chat.id, sent.id, &reply.text);
    }
    Ok(())
}

async fn handle_button(
    purifiers: Arc<Purifiers>,
    bot: AssistantBot,
    query: CallbackQuery,
    ctx: Arc<AppContext>,
) -> HandlerResult {
    let settings = current_settings(&ctx);
    let data = query.data.as_deref().unwrap_or_default();
    let message = query.regular_message();

    let reply = match panel::parse_callback(data) {
        Some((purifier, _)) if !settings.devices().contains_key(purifier) => {
            Reply::error(format!("{purifier} is no longer configured"))
        }
        Some((purifier, words)) => {
            // Tracked first, so that the refresh along with the purifier
            // updates this panel too.
            if let Some(message) = message {
                purifiers
                    .panels
                    .track(purifier, message.chat.id, message.id, "");
            }
            match command::parse(&format!("{purifier} {words}"), &settings) {
                Ok(request) => purifiers.run(&ctx, Some(&bot), request).await,
                Err(problem) => Reply::error(problem),
            }
        }
        None => Reply::error("unknown button".to_string()),
    };

    let mut answer = bot
        .answer_callback_query(query.id.clone())
        .text(reply.toast());
    if reply.failed {
        answer = answer.show_alert(true);
    }
    answer.await?;

    let Some(message) = message else {
        return Ok(());
    };
    match (&reply.panel_of, reply.keyboard) {
        // Panels were refreshed along with the purifier.
        (Some(_), _) => {}
        // A picker replaces the panel's buttons.
        (None, Some(keyboard)) => {
            let edit = bot
                .edit_message_text(message.chat.id, message.id, reply.text)
                .parse_mode(ParseMode::Html)
                .reply_markup(keyboard)
                .await;
            match edit {
                Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Anything else (e.g. the info) is posted under the panel.
        (None, None) if !reply.failed => {
            bot.send_message(message.chat.id, reply.text)
                .parse_mode(ParseMode::Html)
                .reply_parameters(ReplyParameters::new(message.id).allow_sending_without_reply())
                .await?;
        }
        (None, None) => {}
    }
    Ok(())
}

/// Runs one `/air` command outside Telegram (the `air` CLI command),
/// returning the plain-text result.
pub async fn run_once(ctx: &AppContext, args: &str) -> Result<String, String> {
    let purifiers = Purifiers::new(philips_factory());
    let request = command::parse(args, &current_settings(ctx))?;
    let reply = purifiers.run(ctx, None, request).await;
    if reply.failed {
        Err(reply.plain)
    } else {
        Ok(reply.plain)
    }
}

/// Prints what `purifier` reports until interrupted (the `air watch` CLI
/// command): the whole state, then each change (but the [`NOISY_KEYS`]), so
/// that pressing a button on the purifier shows its key.
pub async fn watch_once(ctx: &AppContext, purifier: Option<&str>) -> Result<(), String> {
    let settings = current_settings(ctx);
    let (name, config) = settings.device(purifier)?;
    let connection = philips::connect(&config.address);
    // Subscribed first, so nothing is missed between the two.
    let mut reports = connection.watch();
    let mut last = connection
        .status()
        .await
        .map_err(|error| error.to_string())?;
    println!(
        "{name}: {}",
        serde_json::to_string(&last).map_err(|error| error.to_string())?
    );

    while let Some(reported) = reports.next().await {
        for change in changes(&last, &reported) {
            println!("{name}: {change}");
        }
        last = reported;
    }
    Ok(())
}

/// The keys whose values differ, as `key: before → after`.
fn changes(before: &Reported, after: &Reported) -> Vec<String> {
    after
        .iter()
        .filter(|(key, value)| {
            !NOISY_KEYS.contains(&key.as_str()) && before.get(*key) != Some(value)
        })
        .map(|(key, value)| match before.get(key) {
            Some(old) => format!("{key}: {old} → {value}"),
            None => format!("{key}: {value}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        driver::fake::FakeDriver,
        model::{Display, Known, Preset, Timer},
        *,
    };
    use crate::test_support::context;

    const CONFIG: &str = r#"
[telegram]
bot_token = "t"
error_logs_chat_id = -1
owner_id = 1

[modules.purifier.devices.bedroom]
address = "192.168.1.60"
"#;

    async fn setup(driver: Arc<FakeDriver>) -> (Arc<AppContext>, Purifiers) {
        let factory: DriverFactory = {
            let driver = Arc::clone(&driver);
            Arc::new(move |_| Arc::clone(&driver) as Arc<dyn PurifierDriver>)
        };
        let ctx = context(
            CONFIG,
            vec![Arc::new(PurifierModule::with_factory(Arc::clone(&factory)))],
        )
        .await;
        (ctx, Purifiers::new(factory))
    }

    async fn run(purifiers: &Purifiers, ctx: &AppContext, args: &str) -> Reply {
        let request = command::parse(args, &current_settings(ctx)).unwrap();
        purifiers.run(ctx, None, request).await
    }

    #[tokio::test]
    async fn the_panel_shows_the_state() {
        let driver = FakeDriver::new();
        let (ctx, purifiers) = setup(Arc::clone(&driver)).await;

        let reply = run(&purifiers, &ctx, "").await;
        assert!(!reply.failed);
        assert_eq!(reply.panel_of.as_deref(), Some("bedroom"));
        assert!(reply.text.contains("on, auto (fan low)"), "{}", reply.text);
        assert!(reply.keyboard.is_some());
        assert_eq!(reply.toast(), "bedroom: on, auto (fan low)");
    }

    #[tokio::test]
    async fn changes_are_applied() {
        let driver = FakeDriver::new();
        let (ctx, purifiers) = setup(Arc::clone(&driver)).await;

        let reply = run(&purifiers, &ctx, "turbo").await;
        assert!(!reply.failed, "{}", reply.plain);
        assert_eq!(driver.current().preset, Some(Known::Is(Preset::Turbo)));

        run(&purifiers, &ctx, "bedroom display dim").await;
        run(&purifiers, &ctx, "timer 4h").await;
        assert_eq!(driver.current().display, Some(Known::Is(Display::Dim)));
        assert_eq!(driver.current().timer, Some(Known::Is(Timer::Hours(4))));

        run(&purifiers, &ctx, "toggle").await;
        assert!(!driver.current().on);
        run(&purifiers, &ctx, "toggle").await;
        assert!(driver.current().on);
    }

    #[tokio::test]
    async fn changes_made_on_the_purifier_show() {
        let driver = FakeDriver::new();
        let (ctx, purifiers) = setup(Arc::clone(&driver)).await;
        let mut pushed = driver.watch();

        driver.change_externally(|state| state.preset = Some(Known::Is(Preset::Sleep)));
        assert_eq!(
            pushed.next().await.unwrap().preset,
            Some(Known::Is(Preset::Sleep))
        );
        let reply = run(&purifiers, &ctx, "status").await;
        assert!(reply.plain.contains("on, sleep"), "{}", reply.plain);
    }

    #[tokio::test]
    async fn what_the_model_cant_do_is_an_error() {
        let driver = FakeDriver::new();
        let (ctx, purifiers) = setup(Arc::clone(&driver)).await;

        let reply = run(&purifiers, &ctx, "display auto").await;
        assert!(reply.failed);
        assert!(reply.panel_of.is_none(), "the panel stays as it is");
        assert!(driver.changes.lock().unwrap().is_empty());

        let reply = run(&purifiers, &ctx, "timer 13h").await;
        assert!(reply.failed, "{}", reply.plain);
    }

    #[tokio::test]
    async fn unreachable_purifiers_show_the_error() {
        let (ctx, purifiers) = setup(FakeDriver::unreachable()).await;
        let reply = run(&purifiers, &ctx, "turbo").await;
        assert!(reply.failed);
        assert_eq!(reply.panel_of.as_deref(), Some("bedroom"));
        assert!(reply.plain.contains("couldn't reach"), "{}", reply.plain);
    }

    #[tokio::test]
    async fn pickers_replace_the_buttons() {
        let (ctx, purifiers) = setup(FakeDriver::new()).await;
        for args in ["display", "timer"] {
            let reply = run(&purifiers, &ctx, args).await;
            assert!(!reply.failed);
            assert!(reply.panel_of.is_none(), "not a live panel");
            assert!(reply.keyboard.is_some());
        }
    }

    #[tokio::test]
    async fn info_raw_list_and_help() {
        let (ctx, purifiers) = setup(FakeDriver::new()).await;
        assert!(
            run(&purifiers, &ctx, "info")
                .await
                .plain
                .starts_with("bedroom:")
        );
        assert!(run(&purifiers, &ctx, "raw").await.plain.contains("D03102"));
        assert!(
            run(&purifiers, &ctx, "list")
                .await
                .plain
                .contains("• bedroom (default)")
        );
        assert_eq!(run(&purifiers, &ctx, "help").await.plain, USAGE);
    }

    #[test]
    fn changes_list_the_keys_that_moved() {
        let reported = |value: serde_json::Value| value.as_object().unwrap().clone();
        let before = reported(json!({"D03102": 1, "D0310C": 0, "D03221": 12}));
        let after = reported(json!({"D03102": 1, "D0310C": 18, "D03221": 12, "D03103": 1}));
        assert_eq!(changes(&before, &after), ["D0310C: 0 → 18", "D03103: 1"]);
        assert!(changes(&after, &after).is_empty());

        let noisy = reported(json!({"Runtime": 1, "rssi": -50, "free_memory": 9}));
        let quieter = reported(json!({"Runtime": 2, "rssi": -55, "free_memory": 8}));
        assert!(changes(&noisy, &quieter).is_empty());
    }
}
