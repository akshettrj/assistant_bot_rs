//! The updates. `/img <steps>` in reply to an image (or as its caption)
//! renders it right away; `/img` alone, or an image sent in a private chat,
//! opens a [`panel`]. Results go back as documents, which Telegram doesn't
//! compress again.

mod info;
mod panel;
mod picker;

use std::{path::PathBuf, sync::Arc};

use teloxide::{
    net::Download,
    prelude::*,
    types::{
        ChatAction, Document, ExternalReplyInfoKind, FileId, InputFile, Me, MessageId, MessageKind,
        ParseMode, PhotoSize, ReplyParameters,
    },
    utils::html::{bold, code_inline, escape},
};

pub use self::panel::{MediaInput, handle_button, handle_input};
use super::{
    Command, ID,
    image::{
        engine::{Probe, Rendered},
        grammar,
        panel::{human_bytes, result_keyboard},
        recipe::Recipe,
    },
    service::{Finished, MediaState},
    session::Input,
    settings::MediaSettings,
};
use crate::{
    bot::AssistantBot, context::AppContext, modules::HandlerResult, settings::SnapshotExt,
};

/// The largest file a bot may download from Telegram's own Bot API server.
const MAX_DOWNLOAD: u64 = 20 * 1024 * 1024;
/// The largest file it may send.
const MAX_UPLOAD: u64 = 50 * 1024 * 1024;

/// The extensions of image files sent with a vague MIME type.
const IMAGE_EXTENSIONS: [&str; 11] = [
    "jpg", "jpeg", "png", "webp", "gif", "heic", "heif", "avif", "jxl", "tif", "tiff",
];

/// A Telegram file to work on.
#[derive(Clone, Debug)]
struct Source {
    id: FileId,
    unique_id: String,
    size: u64,
    name: Option<String>,
    /// Sent as a photo, which Telegram compressed.
    compressed: bool,
}

impl Source {
    /// The file of a session.
    fn stored(input: &Input) -> Self {
        Self {
            id: FileId(input.file_id.clone()),
            unique_id: input.unique_id.clone(),
            size: input.probe.bytes,
            name: input.name.clone(),
            compressed: input.compressed,
        }
    }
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

/// An image sent in a private chat, which gets a panel, unless its caption
/// is a command (another module's, routed after this one).
pub fn private_image(msg: Message, me: Me) -> Option<Message> {
    let user = msg.from.as_ref()?;
    let command = msg
        .caption()
        .is_some_and(|caption| caption.starts_with('/'));
    if !msg.chat.is_private() || user.is_bot || user.id == me.id || command {
        return None;
    }
    let is_image = msg.photo().is_some()
        || msg.document().is_some_and(|document| {
            let mime = document.mime_type.as_ref();
            mime.is_some_and(|mime| mime.type_() == "image")
                || document.file_name.as_deref().is_some_and(|name| {
                    name.rsplit_once('.').is_some_and(|(_, extension)| {
                        IMAGE_EXTENSIONS.contains(&extension.to_lowercase().as_str())
                    })
                })
        });
    is_image.then_some(msg)
}

pub async fn handle_private_image(
    bot: AssistantBot,
    msg: Message,
    ctx: Arc<AppContext>,
    state: Arc<MediaState>,
) -> HandlerResult {
    let (Some(source), Some(user)) = (own_source(&msg), msg.from.as_ref()) else {
        return Ok(());
    };
    panel::open(&bot, &ctx, &state, &msg, source, user.id).await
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
    let (Some(source), Some(user), false) = (source_to_use(msg), msg.from.as_ref(), args == "help")
    else {
        return reply(bot, msg, usage()).await;
    };
    let here = (msg.chat.id, msg.id);
    match args.to_lowercase().as_str() {
        "" => return panel::open(bot, ctx, state, msg, source, user.id).await,
        "info" => return info::send_info(bot, ctx, state, here, &source, None, None).await,
        // Not `meta`, the step that keeps the metadata.
        "exif" | "metadata" => {
            return info::send_exif(bot, ctx, state, here, &source).await;
        }
        _ => {}
    }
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

    let settings = current_settings(ctx);
    let input = match fetch(bot, state, &settings, msg.chat.id, &source).await {
        Ok(input) => input,
        Err(problem) => return reply(bot, msg, problem).await,
    };
    let finished = match state.render_image(&settings, &input, &recipe).await {
        Ok(finished) => finished,
        Err(error) => {
            tracing::info!(%error, recipe = %recipe, "couldn't render an image");
            return reply(bot, msg, format!("❌ {}", escape(&error.to_string()))).await;
        }
    };
    deliver(bot, msg.chat.id, msg.id, &source, &finished, &recipe).await
}

/// The file of `source`, downloaded (or cached), showing that the bot is at
/// work in `chat`; else what to tell the user.
async fn fetch(
    bot: &AssistantBot,
    state: &MediaState,
    settings: &MediaSettings,
    chat: ChatId,
    source: &Source,
) -> Result<PathBuf, String> {
    if source.size > MAX_DOWNLOAD {
        return Err("❌ That file is too big: bots can download files up to 20 MB.".into());
    }
    if let Err(error) = bot.send_chat_action(chat, ChatAction::UploadDocument).await {
        tracing::debug!(%error, "couldn't show the upload action");
    }
    let cache = state.cache(settings).map_err(|error| {
        tracing::warn!(%error, "couldn't open the media cache");
        "❌ I couldn't store the file: see the logs.".to_string()
    })?;
    cache
        .get_or_fetch(&source.unique_id, settings.cache_bytes(), || {
            download(bot, &source.id)
        })
        .await
        .map_err(|error| {
            tracing::warn!(%error, "couldn't download a file");
            "❌ I couldn't download the file.".to_string()
        })
}

async fn download(bot: &AssistantBot, id: &FileId) -> anyhow::Result<Vec<u8>> {
    let file = bot.get_file(id.clone()).await?;
    let mut data = Vec::new();
    bot.download_file(&file.path, &mut data).await?;
    Ok(data)
}

/// Sends a rendered image to `chat`, in reply to `reply_to`.
async fn deliver(
    bot: &AssistantBot,
    chat: ChatId,
    reply_to: MessageId,
    source: &Source,
    finished: &Finished,
    recipe: &Recipe,
) -> HandlerResult {
    let rendered = &finished.rendered;
    if rendered.bytes > MAX_UPLOAD {
        let text = "❌ The result is over 50 MB, more than bots may send: make it smaller.";
        return send(bot, chat, reply_to, text.to_string()).await;
    }
    let name = file_name(source.name.as_deref(), rendered);
    bot.send_document(chat, InputFile::file(&rendered.path).file_name(name))
        .caption(caption(
            &finished.probe,
            rendered,
            recipe,
            source.compressed,
        ))
        .parse_mode(ParseMode::Html)
        .reply_markup(result_keyboard())
        .reply_parameters(ReplyParameters::new(reply_to).allow_sending_without_reply())
        .await?;
    Ok(())
}

async fn reply(bot: &AssistantBot, msg: &Message, html: String) -> HandlerResult {
    send(bot, msg.chat.id, msg.id, html).await
}

async fn send(
    bot: &AssistantBot,
    chat: ChatId,
    reply_to: MessageId,
    html: String,
) -> HandlerResult {
    bot.send_message(chat, html)
        .parse_mode(ParseMode::Html)
        .reply_parameters(ReplyParameters::new(reply_to).allow_sending_without_reply())
        .await?;
    Ok(())
}

fn usage() -> String {
    format!(
        "{} in reply to an image, or as its caption: alone for a panel of buttons, or with what \
         to do:\n{}\n\ne.g. {}\n{} what it is, {} every tag of its metadata",
        bold("/img"),
        escape(grammar::STEPS),
        code_inline("/img crop 1:1 smart 1080 webp q80"),
        code_inline("/img info"),
        code_inline("/img exif"),
    )
}

/// The file `msg` is about: its own, else the one it replies to (here, or
/// quoted from another chat).
fn source_to_use(msg: &Message) -> Option<Source> {
    if let Some(source) = own_source(msg) {
        return Some(source);
    }
    if let Some(replied) = msg.reply_to_message() {
        return own_source(replied);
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

fn own_source(msg: &Message) -> Option<Source> {
    source(msg.photo(), msg.document())
}

/// A photo's largest size, or a file. What a file is, is found from its
/// bytes once downloaded.
fn source(sizes: Option<&[PhotoSize]>, document: Option<&Document>) -> Option<Source> {
    let (file, name, compressed) = match (sizes, document) {
        // The largest size comes last.
        (Some(sizes), _) => (&sizes.last()?.file, None, true),
        (None, Some(document)) => (&document.file, document.file_name.clone(), false),
        (None, None) => return None,
    };
    Some(Source {
        id: file.id.clone(),
        unique_id: file.unique_id.0.clone(),
        size: u64::from(file.size),
        name,
        compressed,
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
