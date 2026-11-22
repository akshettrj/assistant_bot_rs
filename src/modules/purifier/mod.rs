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
//! - [`panel`] — the control panel, its pickers and the schedules message;
//! - [`live`] — when pushed states are shown on the posted panels;
//! - [`schedule`] — schedules and their grammar;
//! - [`rules`] — rules acting on the air, and their engine;
//! - [`alerts`] — filters, errors and silence worth a message;
//! - [`settings`] — `[modules.purifier]`.

pub mod alerts;
pub mod command;
pub mod driver;
pub mod keymap;
pub mod live;
pub mod model;
pub mod panel;
pub mod philips;
pub mod rules;
pub mod schedule;
pub mod settings;

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use chrono::{DateTime, Timelike, Utc};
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
    alerts::{Alert, Alerts},
    command::{Action, Request, USAGE},
    driver::{DriverFactory, DriverPool, PhilipsPurifier, PurifierDriver, PurifierError},
    live::Throttle,
    model::{Capabilities, PurifierChange, PurifierState},
    philips::Reported,
    rules::{Engine, RuleCommand},
    schedule::ScheduleCommand,
    settings::{DeviceConfig, PurifierSettings, RUNTIME_SETTINGS},
};
use crate::{
    access::AccessPolicy,
    bot::{AssistantBot, MAX_MESSAGE_CHARS, truncate_chars},
    context::AppContext,
    devices::{
        TaskGuard,
        live::Panels,
        schedule::{self as shared, Manage},
    },
    modules::{HandlerResult, Module, ModuleInfo, UpdateHandler},
    scheduling::TimeOfDay,
    settings::{ModuleSettings, SnapshotExt, actor},
};

pub const ID: &str = "purifier";

/// Keys that change on nearly every report, hidden by `air watch`.
const NOISY_KEYS: &[&str] = &["Runtime", "free_memory", "rssi"];

/// How often the watchers follow configuration changes.
const WATCHER_TICK: Duration = Duration::from_secs(30);

/// How often a quiet purifier is checked against `unreachable_alert`.
const SILENCE_CHECK: Duration = Duration::from_secs(60);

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
        let purifiers = Arc::clone(&self.purifiers);
        Some(Box::pin(async move {
            tokio::join!(
                Arc::clone(&purifiers).watch_purifiers(bot.clone(), Arc::clone(&ctx)),
                purifiers.run_schedules(bot, ctx),
            );
        }))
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

/// Who and where a request comes from.
struct Origin<'a> {
    ctx: &'a AppContext,
    /// To refresh the live panels; `None` outside Telegram.
    bot: Option<&'a AssistantBot>,
    user: Option<UserId>,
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

    async fn run(&self, origin: &Origin<'_>, request: Request) -> Reply {
        let settings = current_settings(origin.ctx);
        let action = match request.action {
            Action::Help => return Reply::message(USAGE.to_string()),
            Action::List => return Reply::message(list(&settings)),
            Action::Schedules => return schedules_reply(origin.ctx, &settings, None),
            Action::Schedule(command) => {
                return self.manage_schedule(origin, &settings, command).await;
            }
            Action::Rules => return rules_reply(&settings, None),
            Action::Rule(command) => return self.manage_rule(origin, &settings, command).await,
            action => action,
        };
        let (name, config) = match settings.device(request.purifier.as_deref()) {
            Ok(device) => device,
            Err(problem) => return Reply::error(problem),
        };
        let driver = self.pool.get(name, config).await;

        let reply = match action {
            Action::Help
            | Action::List
            | Action::Schedules
            | Action::Schedule(_)
            | Action::Rules
            | Action::Rule(_) => unreachable!("answered above"),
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
                picker(name, driver.as_ref(), &action).await
            }
        };
        self.show(origin.bot, &reply).await;
        reply
    }

    /// Shows a panel reply on the posted panels too.
    async fn show(&self, bot: Option<&AssistantBot>, reply: &Reply) {
        if let (Some(bot), Some(purifier), Some(keyboard)) = (bot, &reply.panel_of, &reply.keyboard)
        {
            self.panels
                .refresh(bot, purifier, &reply.text, keyboard)
                .await;
        }
    }

    async fn manage_schedule(
        &self,
        origin: &Origin<'_>,
        settings: &PurifierSettings,
        command: ScheduleCommand,
    ) -> Reply {
        const SECTION: &str = "schedules";
        let done = match command {
            ScheduleCommand::Add { name, schedule } => {
                match store_entry(origin, SECTION, &name, &schedule).await {
                    Ok(()) => format!("✅ Added {name}"),
                    Err(error) => return Reply::error(error),
                }
            }
            ScheduleCommand::Manage(Manage::Enable { name, enabled }) => {
                let mut schedule = settings.schedules()[&name].clone();
                schedule.enabled = enabled;
                match store_entry(origin, SECTION, &name, &schedule).await {
                    Ok(()) => toggled(&name, enabled),
                    Err(error) => return Reply::error(error),
                }
            }
            ScheduleCommand::Manage(Manage::Remove(name)) => {
                match remove_entry(origin, SECTION, &name).await {
                    Ok(()) => format!("✅ Removed {name}"),
                    Err(error) => return Reply::error(error),
                }
            }
            ScheduleCommand::Manage(Manage::Run(name)) => {
                match self.run_schedule(origin.bot, settings, &name).await {
                    Ok((purifier, state)) => {
                        format!("⚡ Ran {name} → {purifier}: {}", state.summary())
                    }
                    Err(error) => return Reply::error(format!("`{name}`: {error}")),
                }
            }
        };
        schedules_reply(origin.ctx, &current_settings(origin.ctx), Some(&done))
    }

    async fn manage_rule(
        &self,
        origin: &Origin<'_>,
        settings: &PurifierSettings,
        command: RuleCommand,
    ) -> Reply {
        const SECTION: &str = "rules";
        let done = match command {
            RuleCommand::Add { name, rule } => {
                match store_entry(origin, SECTION, &name, &rule).await {
                    Ok(()) => format!("✅ Added {name}"),
                    Err(error) => return Reply::error(error),
                }
            }
            RuleCommand::Enable { name, enabled } => {
                let mut rule = settings.rules()[&name].clone();
                rule.enabled = enabled;
                match store_entry(origin, SECTION, &name, &rule).await {
                    Ok(()) => toggled(&name, enabled),
                    Err(error) => return Reply::error(error),
                }
            }
            RuleCommand::Remove(name) => match remove_entry(origin, SECTION, &name).await {
                Ok(()) => format!("✅ Removed {name}"),
                Err(error) => return Reply::error(error),
            },
        };
        rules_reply(&current_settings(origin.ctx), Some(&done))
    }

    /// Runs one schedule now; returns its purifier and the final state.
    async fn run_schedule(
        &self,
        bot: Option<&AssistantBot>,
        settings: &PurifierSettings,
        name: &str,
    ) -> Result<(String, PurifierState), PurifierError> {
        let schedule = settings
            .schedules()
            .get(name)
            .ok_or_else(|| PurifierError::Unsupported(format!("there is no schedule `{name}`")))?;
        let (purifier, config) = schedule
            .purifier(settings)
            .and_then(|purifier| settings.devices().get_key_value(purifier))
            .ok_or_else(|| {
                PurifierError::Unsupported("the schedule's purifier is not configured".into())
            })?;
        let driver = self.pool.get(purifier, config).await;

        let change = match schedule
            .action(settings)
            .map_err(PurifierError::Unsupported)?
        {
            Action::Change(change) => change,
            Action::Toggle => PurifierChange {
                on: Some(!driver.state().await?.on),
                ..Default::default()
            },
            _ => unreachable!("schedules only change purifiers"),
        };
        let state = driver.apply(change).await?;
        self.show(
            bot,
            &panel(purifier, driver.as_ref(), Ok(state.clone())).await,
        )
        .await;
        Ok((purifier.to_string(), state))
    }

    /// Runs the schedules as they come due.
    async fn run_schedules(self: Arc<Self>, bot: AssistantBot, ctx: Arc<AppContext>) {
        let mut fired: HashMap<String, DateTime<Utc>> = HashMap::new();
        let mut tick = tokio::time::interval(shared::TICK);

        loop {
            tick.tick().await;
            let snapshot = ctx.settings.current();
            if !snapshot.is_enabled(ID) {
                continue;
            }
            let settings = current_settings(&ctx);
            let now = Utc::now().with_timezone(&snapshot.config.timezone());

            for (name, occurrence) in shared::due(settings.schedules(), now, &fired) {
                fired.insert(name.to_string(), occurrence);
                tracing::info!(schedule = name, "running a purifier schedule");

                let (purifiers, bot, ctx, settings, name) = (
                    Arc::clone(&self),
                    bot.clone(),
                    Arc::clone(&ctx),
                    settings.clone(),
                    name.to_string(),
                );
                tokio::spawn(async move {
                    if let Err(error) = purifiers.run_schedule(Some(&bot), &settings, &name).await {
                        report_failure(&bot, &ctx, &format!("schedule {name}"), &error).await;
                    }
                });
            }
        }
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
                    Arc::clone(&ctx),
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

    /// Follows what `purifier` pushes: sends its alerts, runs its rules, and
    /// shows it on its posted panels (throttled).
    async fn watch_purifier(
        self: Arc<Self>,
        bot: AssistantBot,
        ctx: Arc<AppContext>,
        purifier: String,
        driver: Arc<dyn PurifierDriver>,
    ) {
        tracing::debug!(purifier, "watching the purifier");
        let mut states = driver.watch();
        let mut throttle = Throttle::default();
        let mut rules = Engine::default();
        let mut alerts = Alerts::default();
        let mut capabilities = None;
        let mut last_report = Instant::now();

        loop {
            let state = match tokio::time::timeout(SILENCE_CHECK, states.next()).await {
                Ok(Some(state)) => state,
                Ok(None) => return,
                Err(_) => {
                    let limit = current_settings(&ctx).unreachable_alert();
                    let silent = whole_minutes(last_report.elapsed());
                    if let Some(alert) = alerts.on_silence(silent, limit) {
                        send_alert(&bot, &ctx, &purifier, &alert).await;
                    }
                    continue;
                }
            };
            last_report = Instant::now();
            let settings = current_settings(&ctx);

            for alert in alerts.on_state(&state, settings.filter_alert()) {
                send_alert(&bot, &ctx, &purifier, &alert).await;
            }
            run_rules(
                &bot,
                &ctx,
                &settings,
                &purifier,
                driver.as_ref(),
                &mut rules,
                &state,
            )
            .await;

            if !throttle.should_show(&state, Instant::now()) {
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

/// Feeds `state` to the rules of `purifier`, and applies the ones that fire.
async fn run_rules(
    bot: &AssistantBot,
    ctx: &AppContext,
    settings: &PurifierSettings,
    purifier: &str,
    driver: &dyn PurifierDriver,
    engine: &mut Engine,
    state: &PurifierState,
) {
    let candidates: Vec<_> = settings
        .rules()
        .iter()
        .filter(|(_, rule)| rule.enabled && rule.purifier(settings) == Some(purifier))
        .filter_map(|(name, rule)| rule.candidate(name, settings))
        .collect();
    let local = Utc::now().with_timezone(&ctx.settings.current().config.timezone());
    let Some(time) = TimeOfDay::new(local.hour() as u8, local.minute() as u8) else {
        return;
    };

    for name in engine.on_state(
        &candidates,
        state,
        Instant::now(),
        time,
        settings.manual_hold(),
    ) {
        let Ok(change) = settings.rules()[name].change(settings) else {
            continue;
        };
        tracing::info!(rule = name, purifier, "running a purifier rule");
        if let Err(error) = driver.apply(change).await {
            report_failure(bot, ctx, &format!("rule {name}"), &error).await;
        }
    }
}

/// `duration`, without its seconds (for messages).
fn whole_minutes(duration: Duration) -> Duration {
    Duration::from_secs(duration.as_secs() / 60 * 60)
}

/// Tells the owner about `alert`.
async fn send_alert(bot: &AssistantBot, ctx: &AppContext, purifier: &str, alert: &Alert) {
    tracing::info!(purifier, ?alert, "purifier alert");
    let owner = ctx.settings.current().config.telegram.owner_id;
    if let Err(error) = bot
        .send_message(ChatId::from(owner), escape(&alert.text(purifier)))
        .await
    {
        tracing::warn!(%error, "failed to send a purifier alert");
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

/// Stores `value` as `modules.purifier.<section>.<name>`.
async fn store_entry(
    origin: &Origin<'_>,
    section: &str,
    name: &str,
    value: &impl serde::Serialize,
) -> Result<(), String> {
    let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    origin
        .ctx
        .settings
        .set(
            &format!("modules.{ID}.{section}.{name}"),
            value,
            actor(origin.user),
        )
        .await
        .map(drop)
        .map_err(|error| error.to_string())
}

/// Removes `modules.purifier.<section>.<name>`, unless it comes from the
/// config file.
async fn remove_entry(origin: &Origin<'_>, section: &str, name: &str) -> Result<(), String> {
    match origin
        .ctx
        .settings
        .unset(&format!("modules.{ID}.{section}.{name}"))
        .await
    {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(format!(
            "`{name}` is defined in the config file: remove it there, or pause it"
        )),
        Err(error) => Err(error.to_string()),
    }
}

fn toggled(name: &str, enabled: bool) -> String {
    if enabled {
        format!("✅ Resumed {name}")
    } else {
        format!("✅ Paused {name}")
    }
}

/// The rules, under `header` (what was just done) if any.
fn rules_reply(settings: &PurifierSettings, header: Option<&str>) -> Reply {
    let list = panel::rules_text(settings);
    let plain_list = if settings.rules().is_empty() {
        "No purifier rules yet.".to_string()
    } else {
        settings
            .rules()
            .iter()
            .map(|(name, rule)| {
                let status = if rule.enabled { "▶️" } else { "⏸" };
                format!("{status} {name} — {}", rule.describe(settings))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Reply {
        text: header.map_or(list.clone(), |header| {
            format!("{}\n\n{list}", escape(header))
        }),
        plain: format!("{}\n{plain_list}", header.unwrap_or("Purifier rules:")),
        keyboard: Some(panel::rules_keyboard(settings)),
        failed: false,
        panel_of: None,
    }
}

/// The schedules, under `header` (what was just done) if any.
fn schedules_reply(ctx: &AppContext, settings: &PurifierSettings, header: Option<&str>) -> Reply {
    let now = Utc::now().with_timezone(&ctx.settings.current().config.timezone());
    let list = panel::schedules_text(settings, now);
    let plain_list = if settings.schedules().is_empty() {
        "No purifier schedules yet.".to_string()
    } else {
        settings
            .schedules()
            .iter()
            .map(|(name, schedule)| {
                format!(
                    "{} {name} — {} ({})",
                    if schedule.enabled { "▶️" } else { "⏸" },
                    schedule.describe(settings),
                    shared::next_run(schedule, now)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Reply {
        text: header.map_or(list.clone(), |header| {
            format!("{}\n\n{list}", escape(header))
        }),
        plain: format!("{}\n{plain_list}", header.unwrap_or("Purifier schedules:")),
        keyboard: Some(panel::schedules_keyboard(settings)),
        failed: false,
        panel_of: None,
    }
}

/// Tells the error logs chat that a schedule or a rule failed.
async fn report_failure(bot: &AssistantBot, ctx: &AppContext, what: &str, error: &PurifierError) {
    tracing::warn!(what, %error, "purifier automation failed");
    let chat = ctx.settings.current().config.telegram.error_logs_chat_id;
    let text = format!(
        "🌬 Purifier {} failed: {}",
        escape(what),
        escape(&error.to_string())
    );
    if let Err(error) = bot.send_message(chat, text).await {
        tracing::warn!(%error, "failed to report a purifier automation's failure");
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
    let origin = Origin {
        ctx: &ctx,
        bot: Some(&bot),
        user: msg.from.as_ref().map(|user| user.id),
    };
    let reply = match command::parse(&args, &current_settings(&ctx)) {
        Ok(request) => purifiers.run(&origin, request).await,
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
    let origin = Origin {
        ctx: &ctx,
        bot: Some(&bot),
        user: Some(query.from.id),
    };

    let reply = match panel::parse_callback(data) {
        Some((panel::NO_PURIFIER, words)) => match command::parse(words, &settings) {
            Ok(request) => purifiers.run(&origin, request).await,
            Err(problem) => Reply::error(problem),
        },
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
                Ok(request) => purifiers.run(&origin, request).await,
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
    let origin = Origin {
        ctx,
        bot: None,
        user: None,
    };
    let reply = purifiers.run(&origin, request).await;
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
        let origin = Origin {
            ctx,
            bot: None,
            user: Some(UserId(1)),
        };
        purifiers.run(&origin, request).await
    }

    #[tokio::test]
    async fn schedules_are_added_paused_run_and_removed() {
        let driver = FakeDriver::new();
        let (ctx, purifiers) = setup(Arc::clone(&driver)).await;

        let reply = run(&purifiers, &ctx, "schedule add night 23:00 sleep").await;
        assert!(!reply.failed, "{}", reply.plain);
        assert!(reply.plain.starts_with("✅ Added night"), "{}", reply.plain);
        let settings = current_settings(&ctx);
        assert_eq!(settings.schedules()["night"].action, "sleep");

        run(&purifiers, &ctx, "schedule night pause").await;
        assert!(!current_settings(&ctx).schedules()["night"].enabled);
        let list = run(&purifiers, &ctx, "schedules").await;
        assert!(
            list.plain
                .contains("⏸ night — 23:00 daily · sleep (paused)"),
            "{}",
            list.plain
        );

        let ran = run(&purifiers, &ctx, "schedule night run").await;
        assert!(
            ran.plain.starts_with("⚡ Ran night → bedroom: on, sleep"),
            "{}",
            ran.plain
        );
        assert_eq!(driver.current().preset, Some(Known::Is(Preset::Sleep)));

        run(&purifiers, &ctx, "schedule night remove").await;
        assert!(current_settings(&ctx).schedules().is_empty());
    }

    #[tokio::test]
    async fn rules_are_added_paused_and_removed() {
        let (ctx, purifiers) = setup(FakeDriver::new()).await;

        let reply = run(
            &purifiers,
            &ctx,
            "rule add boost between 07:00 23:00 when pm25 above 55 for 5m turbo",
        )
        .await;
        assert!(reply.plain.starts_with("✅ Added boost"), "{}", reply.plain);
        assert!(
            reply
                .plain
                .contains("▶️ boost — pm25 above 55 for 5m → turbo · 07:00-23:00"),
            "{}",
            reply.plain
        );

        run(&purifiers, &ctx, "rule boost pause").await;
        assert!(!current_settings(&ctx).rules()["boost"].enabled);
        assert!(
            run(&purifiers, &ctx, "rules")
                .await
                .plain
                .contains("⏸ boost")
        );

        let invalid = command::parse(
            "rule add bad when pm25 above 5 toggle",
            &current_settings(&ctx),
        );
        assert!(invalid.unwrap_err().contains("isn't a change"));

        run(&purifiers, &ctx, "rule boost remove").await;
        assert!(current_settings(&ctx).rules().is_empty());
    }

    #[test]
    fn automation_settings_have_defaults() {
        let settings = PurifierSettings::default();
        assert_eq!(settings.manual_hold(), Duration::from_secs(60 * 60));
        assert_eq!(settings.filter_alert(), 10);
        assert_eq!(settings.unreachable_alert(), Duration::from_secs(30 * 60));
        assert_eq!(
            whole_minutes(Duration::from_secs(31 * 60 + 59)),
            Duration::from_secs(31 * 60)
        );
    }

    #[tokio::test]
    async fn schedules_from_the_config_file_stay() {
        let config = format!(
            "{CONFIG}\n[modules.purifier.schedules.night]\nat = \"23:00\"\naction = \"sleep\"\n"
        );
        let driver = FakeDriver::new();
        let factory: DriverFactory = {
            let driver = Arc::clone(&driver);
            Arc::new(move |_| Arc::clone(&driver) as Arc<dyn PurifierDriver>)
        };
        let ctx = context(
            &config,
            vec![Arc::new(PurifierModule::with_factory(Arc::clone(&factory)))],
        )
        .await;
        let purifiers = Purifiers::new(factory);

        let reply = run(&purifiers, &ctx, "schedule night remove").await;
        assert!(reply.failed);
        assert!(reply.plain.contains("config file"), "{}", reply.plain);
        assert!(
            purifiers
                .run_schedule(None, &current_settings(&ctx), "nope")
                .await
                .is_err()
        );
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
