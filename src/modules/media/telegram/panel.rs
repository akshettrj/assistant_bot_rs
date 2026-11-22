//! The panel: a message of buttons under an image, whose recipe is kept in a
//! [session](crate::modules::media::session) so that its buttons, which only
//! carry the session's id, survive restarts. Buttons edit the recipe, ✅
//! Apply renders it, and typed answers (⌨️) go through the shared prompts.

use std::sync::Arc;

use chrono::Utc;
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{InlineKeyboardMarkup, MessageId, ParseMode, ReplyParameters},
    utils::html::escape,
};

use super::{Source, current_settings, deliver, fetch, info, own_source, picker, reply, send};
use crate::{
    bot::AssistantBot,
    context::AppContext,
    modules::{
        HandlerResult,
        media::{
            ID,
            image::panel::{Action, EDIT_RESULT, Slot, View, answer, keyboard, text},
            service::MediaState,
            session::{self, Input, Session, SessionError, State},
        },
    },
    prompts::{self, Answer},
    settings::SnapshotExt,
};

/// A question about a slot of a session's recipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaInput {
    session: i32,
    slot: Slot,
    /// The panel to refresh.
    panel: MessageId,
}

/// Opens a panel on `source`, owned by `owner`, in reply to `msg`.
pub(super) async fn open(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    msg: &Message,
    source: Source,
    owner: UserId,
) -> HandlerResult {
    let settings = current_settings(ctx);
    let path = match fetch(bot, state, &settings, msg.chat.id, &source).await {
        Ok(path) => path,
        Err(problem) => return reply(bot, msg, problem).await,
    };
    let probe = match state.probe_image(&settings, &path).await {
        Ok(probe) => probe,
        Err(error) => return reply(bot, msg, format!("❌ {}", escape(&error.to_string()))).await,
    };
    let input = Input {
        file_id: source.id.0.clone(),
        unique_id: source.unique_id.clone(),
        name: source.name.clone(),
        compressed: source.compressed,
        probe,
    };
    let session = session::open(&ctx.db, msg.chat.id, owner, State::new(input), Utc::now()).await?;

    let keep = settings.defaults.keep_metadata;
    let sent = bot
        .send_message(msg.chat.id, text(&session.state, keep))
        .parse_mode(ParseMode::Html)
        .reply_markup(keyboard(session.id, &session.state, View::Main, keep))
        .reply_parameters(ReplyParameters::new(msg.id).allow_sending_without_reply())
        .await?;
    session::shown_on(&ctx.db, session.id, sent.id).await?;
    Ok(())
}

/// A press on a panel's button, or on a result's.
pub async fn handle_button(
    bot: AssistantBot,
    query: CallbackQuery,
    ctx: Arc<AppContext>,
    state: Arc<MediaState>,
) -> HandlerResult {
    let data = query.data.as_deref().unwrap_or_default();
    let Some(message) = query.regular_message() else {
        return toast(&bot, &query, "This button no longer works", true).await;
    };
    if data == EDIT_RESULT {
        return edit_result(&bot, &ctx, &state, &query, message).await;
    }
    let Some((id, action)) = Action::parse(data) else {
        return toast(&bot, &query, "This button no longer works", true).await;
    };

    let mut session = match session::find(&ctx.db, id, Utc::now()).await {
        Ok(session) => session,
        Err(SessionError::Expired) => {
            // Its buttons won't work again.
            let _ = bot
                .edit_message_reply_markup(message.chat.id, message.id)
                .await;
            return toast(&bot, &query, &SessionError::Expired.to_string(), true).await;
        }
        Err(error) => return Err(error.into()),
    };
    let settings = ctx.settings.current();
    if query.from.id != session.owner && query.from.id != settings.access().owner_id() {
        return toast(
            &bot,
            &query,
            "This isn't your panel: send the image yourself",
            true,
        )
        .await;
    }
    let keep = current_settings(&ctx).defaults.keep_metadata;

    match action {
        Action::Pick(pick) => {
            picker::press(&bot, &ctx, &state, &query, message, session, pick).await
        }
        Action::Info | Action::Exif => {
            toast(&bot, &query, "", false).await?;
            let input = session.state.input();
            let (here, source) = ((message.chat.id, message.id), Source::stored(input));
            if action == Action::Info {
                let probe = Some(input.probe);
                info::send_info(&bot, &ctx, &state, here, &source, probe, Some(session.id)).await
            } else {
                info::send_exif(&bot, &ctx, &state, here, &source).await
            }
        }
        Action::Show(view) => {
            show(&bot, &session, message, view, keep).await?;
            toast(&bot, &query, "", false).await
        }
        Action::Ask(slot) => {
            toast(&bot, &query, "", false).await?;
            ask(&bot, &ctx, &session, message, query.from.id, slot).await
        }
        Action::Apply => {
            toast(&bot, &query, "⏳ Working on it…", false).await?;
            apply(&bot, &ctx, &state, &session, message).await
        }
        Action::Close => {
            session::close(&ctx.db, session.id).await?;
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
            toast(&bot, &query, "Closed", false).await
        }
        action => {
            if !action.edit(&mut session.state.recipe, keep) {
                return toast(&bot, &query, "Pick a ratio or a size first", false).await;
            }
            session::save(&ctx.db, &session).await?;
            show(&bot, &session, message, view_after(action), keep).await?;
            toast(&bot, &query, "", false).await
        }
    }
}

/// The menu shown once `action` has edited the recipe: the crop's, while a
/// ratio's anchor may still change, else the main one.
fn view_after(action: Action) -> View {
    match action {
        Action::Ratio(_) | Action::Anchor => View::Crop,
        _ => View::Main,
    }
}

/// Opens a panel on a result, from its 🎛 button.
async fn edit_result(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    query: &CallbackQuery,
    message: &Message,
) -> HandlerResult {
    let Some(source) = own_source(message) else {
        return toast(bot, query, "This button no longer works", true).await;
    };
    toast(bot, query, "", false).await?;
    open(bot, ctx, state, message, source, query.from.id).await
}

/// Shows `view` of the session's panel on `message`.
async fn show(
    bot: &AssistantBot,
    session: &Session,
    message: &Message,
    view: View,
    keep: bool,
) -> HandlerResult {
    edit(
        bot,
        message.chat.id,
        message.id,
        text(&session.state, keep),
        keyboard(session.id, &session.state, view, keep),
    )
    .await
}

async fn edit(
    bot: &AssistantBot,
    chat: ChatId,
    message: MessageId,
    html: String,
    keyboard: InlineKeyboardMarkup,
) -> HandlerResult {
    let result = bot
        .edit_message_text(chat, message, html)
        .parse_mode(ParseMode::Html)
        .reply_markup(keyboard)
        .await;
    match result {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Shows the main menu of the session's panel, e.g. once the picker set a
/// crop.
pub(super) async fn refresh_panel(
    bot: &AssistantBot,
    session: &Session,
    keep: bool,
) -> HandlerResult {
    let Some(panel) = session.message else {
        return Ok(());
    };
    edit(
        bot,
        session.chat,
        panel,
        text(&session.state, keep),
        keyboard(session.id, &session.state, View::Main, keep),
    )
    .await
}

/// Answers a button press, with `text` if there is one.
pub(super) async fn toast(
    bot: &AssistantBot,
    query: &CallbackQuery,
    text: &str,
    alert: bool,
) -> HandlerResult {
    let mut answer = bot.answer_callback_query(query.id.clone());
    if !text.is_empty() {
        answer = answer.text(text).show_alert(alert);
    }
    answer.await?;
    Ok(())
}

/// Renders the session's recipe and sends the result under the panel.
async fn apply(
    bot: &AssistantBot,
    ctx: &AppContext,
    state: &MediaState,
    session: &Session,
    panel: &Message,
) -> HandlerResult {
    let settings = current_settings(ctx);
    let source = Source::stored(session.state.input());
    let chat = panel.chat.id;
    let path = match fetch(bot, state, &settings, chat, &source).await {
        Ok(path) => path,
        Err(problem) => return send(bot, chat, panel.id, problem).await,
    };
    let recipe = &session.state.recipe;
    match state.render_image(&settings, &path, recipe).await {
        Ok(finished) => deliver(bot, chat, panel.id, &source, &finished, recipe).await,
        Err(error) => {
            tracing::info!(%error, recipe = %recipe, "couldn't render an image");
            send(
                bot,
                chat,
                panel.id,
                format!("❌ {}", escape(&error.to_string())),
            )
            .await
        }
    }
}

async fn ask(
    bot: &AssistantBot,
    ctx: &AppContext,
    session: &Session,
    panel: &Message,
    user: UserId,
    slot: Slot,
) -> HandlerResult {
    let chat = panel.chat.id;
    let question = format!("{}\n\nSend /cancel to stop.", slot.question());
    let sent = bot
        .send_message(chat, question)
        .reply_markup(prompts::force_reply(slot.placeholder()))
        .reply_parameters(ReplyParameters::new(panel.id).allow_sending_without_reply())
        .await?;
    let input = MediaInput {
        session: session.id,
        slot,
        panel: panel.id,
    };
    if let Some(replaced) = ctx.prompts.ask(ID, chat, user, sent.id, false, input) {
        prompts::discard(bot, chat, &replaced, "Replaced").await?;
    }
    Ok(())
}

/// An answer to a panel's question.
pub async fn handle_input(
    bot: AssistantBot,
    msg: Message,
    answer_to: Answer<MediaInput>,
    ctx: Arc<AppContext>,
) -> HandlerResult {
    let chat = msg.chat.id;
    let Some(user) = msg.from.as_ref().map(|user| user.id) else {
        return Ok(());
    };
    let Answer { prompt, data } = answer_to;
    if Answer::<MediaInput>::is_cancel(&msg) {
        ctx.prompts.finish(chat, user);
        prompts::clean_up(&bot, &msg, &prompt, "Cancelled").await?;
        return Ok(());
    }

    let mut session = match session::find(&ctx.db, data.session, Utc::now()).await {
        Ok(session) => session,
        Err(error) => {
            ctx.prompts.finish(chat, user);
            prompts::clean_up(&bot, &msg, &prompt, "").await?;
            return reply(&bot, &msg, format!("❌ {}", escape(&error.to_string()))).await;
        }
    };
    let typed = msg.text().unwrap_or_default();
    if let Err(problem) = answer(data.slot, typed, &mut session.state.recipe) {
        let text = format!("❌ {}\nTry again, or send /cancel.", escape(&problem));
        return reply(&bot, &msg, text).await;
    }

    ctx.prompts.finish(chat, user);
    prompts::clean_up(&bot, &msg, &prompt, "").await?;
    session::save(&ctx.db, &session).await?;
    let keep = current_settings(&ctx).defaults.keep_metadata;
    edit(
        &bot,
        chat,
        data.panel,
        text(&session.state, keep),
        keyboard(session.id, &session.state, View::Main, keep),
    )
    .await
}
