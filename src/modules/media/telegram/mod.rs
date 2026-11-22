//! The updates: `/img <steps>` in reply to an image (or as its caption)
//! renders it and sends the result back as a document, which Telegram
//! doesn't compress again.

use std::sync::Arc;

use teloxide::{
    net::Download,
    prelude::*,
    types::{
        ChatAction, Document, ExternalReplyInfoKind, FileMeta, InputFile, MessageKind, ParseMode,
        PhotoSize, ReplyParameters,
    },
    utils::html::{bold, code_inline, escape},
};

use super::{
    Command, ID,
    image::{
        engine::{Probe, Rendered},
        grammar,
        recipe::Recipe,
    },
    service::MediaState,
    settings::MediaSettings,
};
use crate::{
    bot::AssistantBot, context::AppContext, modules::HandlerResult, settings::SnapshotExt,
};

/// The largest file a bot may download from Telegram's own Bot API server.
const MAX_DOWNLOAD: u32 = 20 * 1024 * 1024;
/// The largest file it may send.
const MAX_UPLOAD: u64 = 50 * 1024 * 1024;

/// A file someone sent, to work on.
#[derive(Clone, Debug)]
struct Source {
    file: FileMeta,
    name: Option<String>,
    /// Sent as a photo, which Telegram compressed.
    compressed: bool,
}

pub async fn handle_command(
    bot: AssistantBot,
    msg: Message,
    command: Command,
    ctx: Arc<AppContext>,
    state: Arc<MediaState>,
) -> HandlerResult {
    match command {
        Command::Img(args) => img(&bot, &msg, args.trim(), &ctx, &state).await,
    }
}

fn current_settings(ctx: &AppContext) -> MediaSettings {
    ctx.settings
        .current()
        .module_settings::<MediaSettings>(ID)
        .cloned()
        .unwrap_or_default()
}

async fn img(
    bot: &AssistantBot,
    msg: &Message,
    args: &str,
    ctx: &AppContext,
    state: &MediaState,
) -> HandlerResult {
    let source = source_to_use(msg);
    let (Some(source), false) = (source, args.is_empty() || args == "help") else {
        return reply(bot, msg, usage()).await;
    };
    let recipe = match grammar::parse(args) {
        Ok(recipe) => recipe,
        Err(error) => {
            let text = format!(
                "❌ {}\n\n{}",
                escape(&error.to_string()),
                escape(grammar::STEPS)
            );
            return reply(bot, msg, text).await;
        }
    };
    if source.file.size > MAX_DOWNLOAD {
        let text = "❌ That file is too big: bots can download files up to 20 MB.";
        return reply(bot, msg, text.to_string()).await;
    }

    let settings = current_settings(ctx);
    if let Err(error) = bot
        .send_chat_action(msg.chat.id, ChatAction::UploadDocument)
        .await
    {
        tracing::debug!(%error, "couldn't show the upload action");
    }
    let cache = state.cache(&settings)?;
    let fetched = cache
        .get_or_fetch(&source.file.unique_id.0, settings.cache_bytes(), || {
            download(bot, &source.file)
        })
        .await;
    let input = match fetched {
        Ok(input) => input,
        Err(error) => {
            tracing::warn!(%error, "couldn't download a file");
            return reply(bot, msg, "❌ I couldn't download the file.".to_string()).await;
        }
    };

    let finished = match state.render_image(&settings, &input, &recipe).await {
        Ok(finished) => finished,
        Err(error) => {
            tracing::info!(%error, recipe = %recipe, "couldn't render an image");
            return reply(bot, msg, format!("❌ {}", escape(&error.to_string()))).await;
        }
    };
    let rendered = &finished.rendered;
    if rendered.bytes > MAX_UPLOAD {
        let text = "❌ The result is over 50 MB, more than bots may send: make it smaller.";
        return reply(bot, msg, text.to_string()).await;
    }

    let name = file_name(source.name.as_deref(), rendered);
    bot.send_document(msg.chat.id, InputFile::file(&rendered.path).file_name(name))
        .caption(caption(
            &finished.probe,
            rendered,
            &recipe,
            source.compressed,
        ))
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(msg.id).allow_sending_without_reply())
        .await?;
    Ok(())
}

async fn download(bot: &AssistantBot, file: &FileMeta) -> anyhow::Result<Vec<u8>> {
    let file = bot.get_file(file.id.clone()).await?;
    let mut data = Vec::new();
    bot.download_file(&file.path, &mut data).await?;
    Ok(data)
}

async fn reply(bot: &AssistantBot, msg: &Message, html: String) -> HandlerResult {
    bot.send_message(msg.chat.id, html)
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(msg.id).allow_sending_without_reply())
        .await?;
    Ok(())
}

fn usage() -> String {
    format!(
        "{} in reply to an image, or as its caption, with what to do:\n{}\n\ne.g. {}",
        bold("/img"),
        escape(grammar::STEPS),
        code_inline("/img crop 1:1 smart 1080 webp q80"),
    )
}

/// The file `msg` is about: its own, else the one it replies to (here, or
/// quoted from another chat).
fn source_to_use(msg: &Message) -> Option<Source> {
    if let Some(source) = source(msg.photo(), msg.document()) {
        return Some(source);
    }
    if let Some(replied) = msg.reply_to_message() {
        return source(replied.photo(), replied.document());
    }
    let MessageKind::Common(common) = &msg.kind else {
        return None;
    };
    match &common.external_reply.as_ref()?.kind {
        ExternalReplyInfoKind::Photo(sizes) => source(Some(sizes), None),
        ExternalReplyInfoKind::Document(document) => source(None, Some(document)),
        _ => None,
    }
}

/// A photo's largest size, or a file. What a file is, is found from its
/// bytes once downloaded.
fn source(sizes: Option<&[PhotoSize]>, document: Option<&Document>) -> Option<Source> {
    if let Some(sizes) = sizes {
        // The largest size comes last.
        return Some(Source {
            file: sizes.last()?.file.clone(),
            name: None,
            compressed: true,
        });
    }
    let document = document?;
    Some(Source {
        file: document.file.clone(),
        name: document.file_name.clone(),
        compressed: false,
    })
}

/// The result's name: the input's, with the new format's extension.
fn file_name(input: Option<&str>, rendered: &Rendered) -> String {
    let stem = input
        .map(|name| name.rsplit_once('.').map_or(name, |(stem, _)| stem))
        .map(|stem| stem.trim().replace(['/', '\\'], "_"))
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| "image".to_string());
    format!("{stem}.{}", rendered.format.extension())
}

/// What changed, and the command that does it again.
fn caption(probe: &Probe, rendered: &Rendered, recipe: &Recipe, compressed: bool) -> String {
    let quality = rendered
        .quality
        .map(|quality| format!(" q{}", quality.get()))
        .unwrap_or_default();
    let frames = if rendered.frames > 1 {
        format!(" · {} frames", rendered.frames)
    } else {
        String::new()
    };
    let mut lines = vec![format!(
        "{} → {} ({}) · {} {}{quality}{frames}",
        human_bytes(probe.bytes),
        human_bytes(rendered.bytes),
        change(probe.bytes, rendered.bytes),
        rendered.size,
        rendered.format,
    )];
    let command = recipe.command();
    if !command.is_empty() {
        lines.push(code_inline(&format!("/img {command}")));
    }
    for note in &rendered.notes {
        lines.push(format!("⚠️ {}", escape(&note.to_string())));
    }
    if compressed {
        lines.push(
            "ℹ️ Telegram compressed this photo: send it as a file for the original quality."
                .to_string(),
        );
    }
    lines.join("\n")
}

/// `900 B`, `214 KB`, `1.8 MB`.
fn human_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KB {
        format!("{bytes} B")
    } else if value < KB * KB {
        format!("{:.0} KB", value / KB)
    } else {
        format!("{:.1} MB", value / KB / KB)
    }
}

/// `−88%`, `+12%`.
fn change(before: u64, after: u64) -> String {
    if before == 0 {
        return "new".to_string();
    }
    let percent = (after as f64 - before as f64) / before as f64 * 100.0;
    match percent.round() as i64 {
        0 => "±0%".to_string(),
        percent if percent < 0 => format!("−{}%", -percent),
        percent => format!("+{percent}%"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::modules::media::image::{
        engine::Note, format::ImageFormat, geometry::Size, grammar::parse, recipe::Quality,
    };

    fn rendered(bytes: u64, notes: Vec<Note>) -> Rendered {
        Rendered {
            path: PathBuf::from("out.webp"),
            format: ImageFormat::Webp,
            size: Size::new(1080, 1080),
            frames: 1,
            quality: Quality::new(80),
            bytes,
            notes,
        }
    }

    fn probe(bytes: u64) -> Probe {
        Probe {
            format: ImageFormat::Jpeg,
            size: Size::new(4000, 3000),
            frames: 1,
            has_icc: false,
            has_exif: true,
            bytes,
        }
    }

    #[test]
    fn captions_say_what_changed_and_how() {
        let recipe = parse("crop 1:1 smart 1080 webp").unwrap();
        let text = caption(
            &probe(1_887_437),
            &rendered(219_136, vec![Note::NotEnlarged]),
            &recipe,
            true,
        );
        assert_eq!(
            text,
            "1.8 MB → 214 KB (−88%) · 1080×1080 WebP q80\n<code>/img crop 1:1 smart 1080 \
             webp</code>\n⚠️ it is already smaller than that: add `up` to enlarge it\nℹ️ Telegram \
             compressed this photo: send it as a file for the original quality."
        );
    }

    #[test]
    fn sizes_and_changes_read_naturally() {
        assert_eq!(human_bytes(900), "900 B");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(change(100, 112), "+12%");
        assert_eq!(change(100, 100), "±0%");
    }

    #[test]
    fn results_keep_the_input_name() {
        let result = rendered(1, vec![]);
        assert_eq!(file_name(Some("IMG_0042.HEIC"), &result), "IMG_0042.webp");
        assert_eq!(file_name(Some("a/b"), &result), "a_b.webp");
        assert_eq!(file_name(None, &result), "image.webp");
    }
}
