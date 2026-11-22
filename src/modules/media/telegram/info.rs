//! `/img info` and ℹ️: what an image is; `/img exif` and 📋: every tag of its
//! metadata.

use teloxide::{
    prelude::*,
    types::{InputFile, MessageId, ParseMode, ReplyParameters},
    utils::html::escape,
};

use super::{Source, current_settings, fetch, send};
use crate::{
    bot::AssistantBot,
    context::AppContext,
    modules::{
        HandlerResult,
        media::{
            image::{
                engine::Probe,
                info::{Listing, info_text, listing},
                panel::info_keyboard,
            },
            service::MediaState,
        },
    },
};

/// Sends what the image of `source` is to `chat`, in reply to `reply_to`.
/// Its probe is taken if known; under a panel's info, `session`'s 📋 button
/// lists every tag, else `/img exif` is suggested.
pub(super) async fn send_info(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    (chat, reply_to): (ChatId, MessageId),
    source: &Source,
    probe: Option<Probe>,
    session: Option<i32>,
) -> HandlerResult {
    let settings = current_settings(ctx);
    let path = match fetch(bot, state, &settings, chat, source).await {
        Ok(path) => path,
        Err(problem) => return send(bot, chat, reply_to, problem).await,
    };
    let probe = match probe {
        Some(probe) => probe,
        None => match state.probe_image(&settings, &path).await {
            Ok(probe) => probe,
            Err(error) => {
                return send(
                    bot,
                    chat,
                    reply_to,
                    format!("❌ {}", escape(&error.to_string())),
                )
                .await;
            }
        },
    };
    let metadata = match state.metadata(&settings, &path).await {
        Ok(metadata) => metadata,
        Err(error) => {
            tracing::info!(%error, "couldn't read an image's metadata");
            None
        }
    };

    let mut text = info_text(
        source.name.as_deref(),
        &probe,
        metadata.as_ref(),
        source.compressed,
    );
    let has_tags = metadata
        .as_ref()
        .is_some_and(|metadata| metadata.stored().next().is_some());
    if has_tags && session.is_none() {
        text.push_str("\nEvery tag: /img exif");
    }
    let mut request = bot
        .send_message(chat, text)
        .parse_mode(ParseMode::Html)
        .link_preview_options(no_preview())
        .reply_parameters(ReplyParameters::new(reply_to).allow_sending_without_reply());
    if let (Some(session), true) = (session, has_tags) {
        request = request.reply_markup(info_keyboard(session));
    }
    request.await?;
    Ok(())
}

/// Sends every tag of the metadata of `source` to `chat`, in reply to
/// `reply_to`: in a message, or as a text file when there are too many.
pub(super) async fn send_exif(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    (chat, reply_to): (ChatId, MessageId),
    source: &Source,
) -> HandlerResult {
    let settings = current_settings(ctx);
    let path = match fetch(bot, state, &settings, chat, source).await {
        Ok(path) => path,
        Err(problem) => return send(bot, chat, reply_to, problem).await,
    };
    let metadata = match state.metadata(&settings, &path).await {
        Ok(Some(metadata)) => metadata,
        Ok(None) => {
            let text = "❌ exiftool isn't installed: see modules.media.tools.exiftool";
            return send(bot, chat, reply_to, text.to_string()).await;
        }
        Err(error) => {
            return send(
                bot,
                chat,
                reply_to,
                format!("❌ {}", escape(&error.to_string())),
            )
            .await;
        }
    };

    match listing(source.name.as_deref(), &metadata) {
        Listing::Message(html) => send(bot, chat, reply_to, html).await,
        Listing::File(text) => {
            let stem = source
                .name
                .as_deref()
                .map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem))
                .unwrap_or("image");
            let file =
                InputFile::memory(text.into_bytes()).file_name(format!("{stem}-metadata.txt"));
            bot.send_document(chat, file)
                .caption("📋 Every tag of its metadata")
                .reply_parameters(ReplyParameters::new(reply_to).allow_sending_without_reply())
                .await?;
            Ok(())
        }
    }
}

/// No preview of the map's link.
fn no_preview() -> teloxide::types::LinkPreviewOptions {
    teloxide::types::LinkPreviewOptions {
        is_disabled: true,
        url: None,
        prefer_small_media: false,
        prefer_large_media: false,
        show_above_text: false,
    }
}
