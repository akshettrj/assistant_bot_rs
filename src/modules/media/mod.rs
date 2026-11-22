//! Media: everyday file work from Telegram. Images can be converted,
//! compressed, cropped, resized and rotated; audio and PDFs come later on the
//! same engine. The design is in `docs/plans/media.md`.
//!
//! The work is done by external programs, run sandboxed by [`tool`]; what
//! they do is decided in Rust beforehand ([`image::recipe`],
//! [`image::geometry`]). [`service`] processes files without Telegram, and
//! [`telegram`] handles the updates.

pub mod cache;
pub mod image;
pub mod kind;
pub mod service;
pub mod settings;
mod telegram;
pub mod tool;

use std::sync::Arc;

use teloxide::{prelude::*, utils::command::BotCommands};

use self::{
    image::engine::{ImageEngine, Vips},
    service::MediaState,
    settings::{MediaSettings, RUNTIME_SETTINGS},
};
use crate::{
    access::AccessPolicy,
    modules::{Module, ModuleInfo, UpdateHandler},
    settings::ModuleSettings,
};

pub const ID: &str = "media";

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

    fn handler(&self) -> UpdateHandler {
        let state = Arc::clone(&self.state);
        dptree::entry().map(move || Arc::clone(&state)).branch(
            Update::filter_message()
                .filter_command::<Command>()
                .endpoint(telegram::handle_command),
        )
    }
}
