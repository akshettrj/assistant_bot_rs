//! Startup orchestration: turns the CLI arguments into a running assistant.

use std::sync::Arc;

use anyhow::Context as _;

use crate::{
    bot,
    cli::{AirCommand, Cli, Command},
    config::AssistantConfig,
    context::AppContext,
    db, modules,
    modules::ModuleRegistry,
    settings::{self, command},
    telemetry,
};

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let load_error = || format!("failed to load `{}`", cli.config.display());
    let base = AssistantConfig::figment(&cli.config).with_context(load_error)?;
    let config = AssistantConfig::from_figment(&base).with_context(load_error)?;
    // The stores re-read the file and the environment on every reload; the
    // startup `base` only checks that the file is valid on its own.
    let source = {
        let path = cli.config.clone();
        move || AssistantConfig::figment(&path)
    };
    let log_filter = telemetry::init(&config.logging)?;

    // The file must be valid on its own: the runtime settings are optional.
    let registry = Arc::new(ModuleRegistry::new(modules::builtin())?);
    registry.validate_config(&config)?;
    for lint in registry.lint_config(&config) {
        tracing::warn!("{lint}");
    }

    match cli.command.unwrap_or_default() {
        Command::CheckConfig => {
            let enabled: Vec<_> = registry
                .iter()
                .map(|module| module.info.id)
                .filter(|id| !config.modules.disabled.contains(*id))
                .collect();
            println!(
                "Configuration is valid (runtime settings not included). Enabled modules: {}",
                enabled.join(", ")
            );
            Ok(())
        }
        Command::Migrate => {
            let db = connect(&config).await?;
            db::migrate(&db)
                .await
                .context("failed to apply the migrations")
        }
        Command::Settings(action) => {
            let db = connect_and_migrate(&config).await?;
            // No log filter handle: changes are for the bot, not this process.
            let settings = settings::load(source, db, Arc::clone(&registry), None)
                .await
                .context("failed to load the runtime settings")?;

            let outcome = command::execute(&settings, action.into(), None).await?;
            println!("{}", botconf::cli::render(&outcome));
            if outcome.change().is_some() {
                eprintln!("note: a running bot applies this after `/config reload` or a restart");
            }
            Ok(())
        }
        Command::Air(command) => {
            let ctx = cli_context(&config, source, registry).await?;
            match command {
                AirCommand::Status { purifier } => {
                    let status = modules::purifier::status_once(&ctx, purifier.as_deref())
                        .await
                        .map_err(|error| anyhow::anyhow!(error))?;
                    println!("{status}");
                    Ok(())
                }
                AirCommand::Raw { purifier } => {
                    let raw = modules::purifier::raw_once(&ctx, purifier.as_deref())
                        .await
                        .map_err(|error| anyhow::anyhow!(error))?;
                    println!("{raw}");
                    Ok(())
                }
                AirCommand::Watch { purifier } => {
                    modules::purifier::watch_once(&ctx, purifier.as_deref())
                        .await
                        .map_err(|error| anyhow::anyhow!(error))
                }
            }
        }
        Command::Light { args } => {
            let ctx = cli_context(&config, source, registry).await?;

            // Terminal-only commands.
            let light = args.get(1).map(String::as_str);
            match args.first().map(String::as_str) {
                Some("watch") => {
                    return modules::lights::watch_once(&ctx, light)
                        .await
                        .map_err(|error| anyhow::anyhow!(error));
                }
                Some("dps") => {
                    let dps = modules::lights::dps_once(&ctx, light)
                        .await
                        .map_err(|error| anyhow::anyhow!(error))?;
                    println!("{dps}");
                    return Ok(());
                }
                _ => {}
            }

            match modules::lights::run_once(&ctx, &args.join(" ")).await {
                Ok(output) => {
                    println!("{output}");
                    Ok(())
                }
                Err(error) => anyhow::bail!("{error}"),
            }
        }
        Command::Run => {
            let db = connect_and_migrate(&config).await?;
            let settings =
                settings::load(source, db.clone(), Arc::clone(&registry), Some(log_filter))
                    .await
                    .context("failed to load the runtime settings")?;

            // Boxed: the dispatcher future is ~30 KB.
            Box::pin(bot::run(AppContext::new(settings, db, registry))).await
        }
    }
}

async fn connect(config: &AssistantConfig) -> anyhow::Result<sea_orm::DatabaseConnection> {
    db::connect(&config.database)
        .await
        .context("failed to connect to the database")
}

/// The context of a command that works on the devices from the terminal
/// (`light`, `air`), without a bot.
async fn cli_context(
    config: &AssistantConfig,
    source: impl botconf::BaseSource,
    registry: Arc<ModuleRegistry>,
) -> anyhow::Result<Arc<AppContext>> {
    let db = connect_and_migrate(config).await?;
    let settings = settings::load(source, db.clone(), Arc::clone(&registry), None)
        .await
        .context("failed to load the runtime settings")?;
    Ok(AppContext::new(settings, db, registry))
}

/// Connects, then applies the pending migrations unless disabled.
async fn connect_and_migrate(
    config: &AssistantConfig,
) -> anyhow::Result<sea_orm::DatabaseConnection> {
    let db = connect(config).await?;
    if config.database.run_migrations {
        db::migrate(&db)
            .await
            .context("failed to apply the migrations")?;
    }
    Ok(db)
}
