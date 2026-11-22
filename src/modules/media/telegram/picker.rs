//! The crop picker: a photo of the image with the crop shown bright and the
//! rest dimmed, and buttons that move and resize the crop. A press updates
//! the caption's numbers at once; the photo follows once the presses stop
//! ([`PREVIEW_DELAY`]), so that a burst of presses renders one preview.

use std::{sync::Arc, time::Duration};

use chrono::Utc;
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{InputFile, InputMedia, InputMediaPhoto, MessageId, ParseMode, ReplyParameters},
    utils::html::escape,
};

use super::{
    Source, current_settings, fetch,
    panel::{refresh_panel, toast},
    send,
};
use crate::{
    bot::AssistantBot,
    context::AppContext,
    modules::{
        HandlerResult,
        media::{
            image::{
                panel::{Pick, picker_caption, picker_keyboard},
                picker::Picker,
                recipe::Crop,
            },
            service::MediaState,
            session::{self, Session},
        },
    },
};

/// How long after the last press the preview is rendered.
const PREVIEW_DELAY: Duration = Duration::from_millis(1500);

/// A press on the crop picker's buttons (or on 🎯 Pick, in the crop menu).
pub(super) async fn press(
    bot: &AssistantBot,
    ctx: &Arc<AppContext>,
    state: &Arc<MediaState>,
    query: &CallbackQuery,
    message: &Message,
    mut session: Session,
    pick: Pick,
) -> HandlerResult {
    if pick == Pick::Open {
        toast(bot, query, "", false).await?;
        return open(bot, ctx, state, &mut session, message).await;
    }
    let Some(mut picker) = session
        .state
        .picker
        .filter(|picker| picker.message == Some(message.id.0))
    else {
        return toast(bot, query, "This picker is closed", true).await;
    };
    let id = session.id;
    let keep = current_settings(ctx).defaults.keep_metadata;

    match pick {
        Pick::Back => {
            close(bot, ctx, state, &mut session, message).await?;
            toast(bot, query, "", false).await
        }
        Pick::Use => {
            let rect = picker.rect;
            session.state.recipe.crop = (!rect.is_whole(picker.within)).then_some(Crop::Rect(rect));
            close(bot, ctx, state, &mut session, message).await?;
            refresh_panel(bot, &session, keep).await?;
            toast(bot, query, "✂️ Crop set", false).await
        }
        Pick::Preview => {
            toast(bot, query, "", false).await?;
            let ticket = state.previews.bump(id);
            refresh_preview(bot, ctx, state, id, ticket).await
        }
        Pick::Smart => {
            toast(bot, query, "🎯 Looking for what matters…", false).await?;
            let settings = current_settings(ctx);
            let input = session.state.input();
            let path =
                match fetch(bot, state, &settings, session.chat, &Source::stored(input)).await {
                    Ok(path) => path,
                    Err(problem) => return send(bot, session.chat, message.id, problem).await,
                };
            let recipe = &session.state.recipe;
            match state
                .focus(&settings, &path, &input.probe, recipe, picker.rect.size())
                .await
            {
                Ok(point) => picker.centre_on(point),
                Err(error) => {
                    let text = format!("❌ {}", escape(&error.to_string()));
                    return send(bot, session.chat, message.id, text).await;
                }
            }
            session.state.picker = Some(picker);
            session::save(&ctx.db, &session).await?;
            let ticket = state.previews.bump(id);
            refresh_preview(bot, ctx, state, id, ticket).await
        }
        pick => {
            pick.edit(&mut picker);
            session.state.picker = Some(picker);
            session::save(&ctx.db, &session).await?;
            let result = bot
                .edit_message_caption(message.chat.id, message.id)
                .caption(picker_caption(&picker))
                .parse_mode(ParseMode::Html)
                .reply_markup(picker_keyboard(id, &picker))
                .await;
            match result {
                Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => {}
                Err(error) => return Err(error.into()),
            }
            toast(bot, query, "", false).await?;
            schedule_preview(bot, ctx, state, id);
            Ok(())
        }
    }
}

/// Opens a picker on the session's image, replacing any open one, in reply
/// to the panel.
async fn open(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    session: &mut Session,
    panel: &Message,
) -> HandlerResult {
    let chat = panel.chat.id;
    let input = session.state.input().clone();
    let recipe = &session.state.recipe;
    let within = recipe.rotate.apply(input.probe.size);
    // From the crop the recipe has, when it can be placed without the image.
    let start = recipe
        .crop
        .filter(|crop| *crop != Crop::Trim)
        .and_then(|crop| crop.rect(within, None).ok());
    let lock = match recipe.crop {
        Some(Crop::Ratio { ratio, .. }) => Some(ratio),
        _ => None,
    };
    let mut picker = Picker::new(within, start, lock);

    let settings = current_settings(ctx);
    let path = match fetch(bot, state, &settings, chat, &Source::stored(&input)).await {
        Ok(path) => path,
        Err(problem) => return send(bot, chat, panel.id, problem).await,
    };
    let previewed = match state
        .preview_crop(&settings, &path, &input.probe, recipe, picker.rect)
        .await
    {
        Ok(previewed) => previewed,
        Err(error) => {
            let text = format!("❌ {}", escape(&error.to_string()));
            return send(bot, chat, panel.id, text).await;
        }
    };

    if let Some(old) = session.state.picker.and_then(|picker| picker.message) {
        let _ = bot.delete_message(chat, MessageId(old)).await;
    }
    let sent = bot
        .send_photo(chat, InputFile::file(&previewed.path))
        .caption(picker_caption(&picker))
        .parse_mode(ParseMode::Html)
        .reply_markup(picker_keyboard(session.id, &picker))
        .reply_parameters(ReplyParameters::new(panel.id).allow_sending_without_reply())
        .await?;
    picker.message = Some(sent.id.0);
    session.state.picker = Some(picker);
    session::save(&ctx.db, session).await?;
    Ok(())
}

/// Closes the session's picker, whose message is `message`.
async fn close(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    session: &mut Session,
    message: &Message,
) -> HandlerResult {
    session.state.picker = None;
    state.previews.forget(session.id);
    session::save(&ctx.db, session).await?;
    if bot
        .delete_message(message.chat.id, message.id)
        .await
        .is_err()
    {
        // Too old to delete: at least its buttons go.
        let _ = bot
            .edit_message_reply_markup(message.chat.id, message.id)
            .await;
    }
    Ok(())
}

/// Renders the preview of session `id` once the presses stop.
fn schedule_preview(bot: &AssistantBot, ctx: &Arc<AppContext>, state: &Arc<MediaState>, id: i32) {
    let ticket = state.previews.bump(id);
    let (bot, ctx, state) = (bot.clone(), Arc::clone(ctx), Arc::clone(state));
    tokio::spawn(async move {
        tokio::time::sleep(PREVIEW_DELAY).await;
        if !state.previews.is_latest(id, ticket) {
            return;
        }
        if let Err(error) = refresh_preview(&bot, &ctx, &state, id, ticket).await {
            tracing::warn!(%error, "couldn't refresh a crop preview");
        }
    });
}

/// Replaces the picker's photo with a preview of its crop, unless a newer
/// preview (`ticket`) was asked for meanwhile.
async fn refresh_preview(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    id: i32,
    ticket: u64,
) -> HandlerResult {
    let session = session::find(&ctx.db, id, Utc::now()).await?;
    let Some(picker) = session.state.picker else {
        return Ok(());
    };
    let Some(message) = picker.message.map(MessageId) else {
        return Ok(());
    };
    let input = session.state.input();
    let settings = current_settings(ctx);
    let path = match fetch(bot, state, &settings, session.chat, &Source::stored(input)).await {
        Ok(path) => path,
        Err(problem) => return send(bot, session.chat, message, problem).await,
    };
    let previewed = state
        .preview_crop(
            &settings,
            &path,
            &input.probe,
            &session.state.recipe,
            picker.rect,
        )
        .await?;
    if !state.previews.is_latest(id, ticket) {
        return Ok(());
    }

    let photo = InputMediaPhoto::new(InputFile::file(&previewed.path))
        .caption(picker_caption(&picker))
        .parse_mode(ParseMode::Html);
    let result = bot
        .edit_message_media(session.chat, message, InputMedia::Photo(photo))
        .reply_markup(picker_keyboard(id, &picker))
        .await;
    match result {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
