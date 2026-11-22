//! Media: everyday file work from Telegram. Images can be converted,
//! compressed, cropped, resized and rotated; audio and PDFs come later on the
//! same engine. The design is in `docs/plans/media.md`.
//!
//! The work is done by external programs, run sandboxed by [`tool`]; what
//! they do is decided in Rust beforehand ([`image::recipe`],
//! [`image::geometry`]). [`service`] processes files without Telegram,
//! [`session`] keeps the panels' state, and [`telegram`] handles the updates.

pub mod cache;
pub mod debounce;
pub mod image;
pub mod kind;
pub mod metadata;
pub mod service;
pub mod session;
pub mod settings;
mod telegram;
pub mod tool;

use std::{sync::Arc, time::Duration};

use chrono::Utc;
use futures::future::BoxFuture;
use teloxide::{prelude::*, utils::command::BotCommands};

use self::{
    image::{
        engine::{ImageEngine, Vips},
        panel::CALLBACK_PREFIX,
    },
    service::MediaState,
    settings::{MediaSettings, RUNTIME_SETTINGS},
};
use crate::{
    access::AccessPolicy,
    bot::AssistantBot,
    context::AppContext,
    modules::{Module, ModuleInfo, UpdateHandler},
    settings::ModuleSettings,
};

pub const ID: &str = "media";

/// How often expired panels are forgotten.
const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

#[derive(BotCommands, Clone, Debug, PartialEq, Eq)]
#[command(rename_rule = "lowercase")]
enum Command {
    #[command(
        description = "convert, compress, crop or resize an image: reply to it with /img webp q80 \
                       (/img help)"
    )]
    Img(String),
}

pub struct MediaModule {
    state: Arc<MediaState>,
}

impl MediaModule {
    /// With libvips.
    pub fn new() -> Self {
        Self::with_images(Arc::new(Vips))
    }

    /// With `images` doing the image work (e.g. a fake in tests).
    pub fn with_images(images: Arc<dyn ImageEngine>) -> Self {
        Self {
            state: Arc::new(MediaState::new(images)),
        }
    }
}

impl Default for MediaModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for MediaModule {
    fn info(&self) -> ModuleInfo {
        ModuleInfo {
            id: ID,
            name: "Media",
            description: "Convert, compress, crop and resize images",
            access: AccessPolicy::Restricted,
        }
    }

    fn commands(&self) -> Vec<teloxide::types::BotCommand> {
        Command::bot_commands()
    }

    fn settings(&self) -> Option<ModuleSettings> {
        Some(ModuleSettings::of::<MediaSettings>(RUNTIME_SETTINGS))
    }

    fn background(
        &self,
        _bot: AssistantBot,
        ctx: Arc<AppContext>,
    ) -> Option<BoxFuture<'static, ()>> {
        Some(Box::pin(async move {
            let mut interval = tokio::time::interval(PURGE_INTERVAL);
            loop {
                interval.tick().await;
                match session::purge(&ctx.db, Utc::now()).await {
                    Ok(0) => {}
                    Ok(purged) => tracing::debug!(purged, "forgot expired media panels"),
                    Err(error) => tracing::warn!(%error, "failed to forget expired media panels"),
                }
            }
        }))
    }

    fn handler(&self) -> UpdateHandler {
        let state = Arc::clone(&self.state);
        dptree::entry()
            .map(move || Arc::clone(&state))
            .branch(
                Update::filter_message()
                    .filter_map(|msg: Message, ctx: Arc<AppContext>| {
                        ctx.prompts.answer::<telegram::MediaInput>(ID, &msg)
                    })
                    .endpoint(telegram::handle_input),
            )
            .branch(
                Update::filter_message()
                    .filter_command::<Command>()
                    .endpoint(telegram::handle_command),
            )
            .branch(
                Update::filter_callback_query()
                    .filter(|query: CallbackQuery| {
                        query
                            .data
                            .as_deref()
                            .is_some_and(|data| data.starts_with(CALLBACK_PREFIX))
                    })
                    .endpoint(telegram::handle_button),
            )
            .branch(
                Update::filter_message()
                    .filter_map(telegram::private_image)
                    .endpoint(telegram::handle_private_image),
            )
    }
}
