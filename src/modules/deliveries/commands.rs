//! `/track`, `/deliveries`, tracking links in messages, and the card's
//! buttons.

use std::sync::Arc;

use chrono::{TimeDelta, Utc};
use teloxide::{
    net::Download,
    prelude::*,
    types::{InlineKeyboardMarkup, MessageId, ReplyParameters},
};

use super::{
    Command, DeliveriesState, Env,
    card::{self, Button},
    curl, links,
    model::{OrderRef, OrderSnapshot, OrderStatus},
    poll,
    provider::{Account, FetchError, Provider},
};
use crate::{
    bot::AssistantBot,
    context::AppContext,
    db::repositories::deliveries::{self as repo, NewAccount, NewOrder},
    modules::HandlerResult,
};

const USAGE: &str = "\
/track <link> — follow a delivery order (Zomato, Blinkit, Bistro)
/track <provider> — follow your orders in progress there (e.g. /track blinkit)
/track — list the orders being followed here
/track stop <n> — stop following order n

/deliveries login <provider> curl <Copy as cURL> — log in with a browser session
/deliveries login <provider> token <access-token> [device-id]
/deliveries accounts — which providers are logged in
/deliveries logout <provider>";

/// The largest login file read (a cURL command is a few KB).
const MAX_LOGIN_FILE: u32 = 64 * 1024;
/// The command poll happens first; the poller picks a new order up after.
const FIRST_POLL_DELAY: TimeDelta = TimeDelta::seconds(30);

// --- Entry points
// -------------------------------------------------------------

pub(super) async fn handle_command(
    bot: AssistantBot,
    msg: Message,
    command: Command,
    ctx: Arc<AppContext>,
    state: Arc<DeliveriesState>,
) -> HandlerResult {
    let env = Env::new(&ctx, &bot, &state);
    let reply = match command {
        Command::Track(args) => track(&env, &msg, args.trim()).await?,
        Command::Deliveries(args) => Some(deliveries(&env, &msg, &args).await),
    };
    if let Some(reply) = reply {
        reply_text(&bot, &msg, &reply).await?;
    }
    Ok(())
}

/// A message with a tracking link in it: follow the first order.
pub(super) async fn handle_link_message(
    bot: AssistantBot,
    msg: Message,
    ctx: Arc<AppContext>,
    state: Arc<DeliveriesState>,
) -> HandlerResult {
    let env = Env::new(&ctx, &bot, &state);
    if let Some(order) = linked_orders(&msg).into_iter().next()
        && let Some(reply) = track_order(&env, &msg, order).await?
    {
        reply_text(&bot, &msg, &reply).await?;
    }
    Ok(())
}

/// A file captioned `/deliveries login <provider> curl`: a cURL command too
/// long for a message.
pub(super) async fn handle_login_file(
    bot: AssistantBot,
    msg: Message,
    ctx: Arc<AppContext>,
    state: Arc<DeliveriesState>,
) -> HandlerResult {
    let env = Env::new(&ctx, &bot, &state);
    let reply = match login_file(&env, &msg).await {
        Ok(text) => deliveries(&env, &msg, &text).await,
        Err(reason) => reason,
    };
    reply_text(&bot, &msg, &reply).await
}

/// Whether `msg` is a file captioned as a login.
pub(super) fn is_login_file(msg: &Message) -> bool {
    msg.document().is_some()
        && msg
            .caption()
            .and_then(|caption| caption.split_whitespace().next())
            .is_some_and(|command| command == "/deliveries" || command.starts_with("/deliveries@"))
}

pub(super) async fn handle_button(
    bot: AssistantBot,
    query: CallbackQuery,
    ctx: Arc<AppContext>,
    state: Arc<DeliveriesState>,
) -> HandlerResult {
    let env = Env::new(&ctx, &bot, &state);
    let answer = match query.data.as_deref().and_then(card::parse_callback) {
        Some((button, order_id)) => press(&env, &query, button, order_id).await,
        None => String::new(),
    };
    bot.answer_callback_query(query.id).text(answer).await?;
    Ok(())
}

/// The delivery orders a message's text and caption link to.
pub(super) fn linked_orders(msg: &Message) -> Vec<OrderRef> {
    let mut orders: Vec<OrderRef> = Vec::new();
    for text in [msg.text(), msg.caption()].into_iter().flatten() {
        // Commands handle their own arguments.
        if text.starts_with('/') {
            continue;
        }
        for token in text.split_whitespace() {
            let token =
                token.trim_matches(|c: char| !c.is_ascii_graphic() || "<>()[]{}\"'".contains(c));
            if let Ok(url) = url::Url::parse(token)
                && let Some(order) = links::detect(&url)
                && !orders.contains(&order)
            {
                orders.push(order);
            }
        }
    }
    orders
}

// --- /track
// -------------------------------------------------------------------

async fn track(env: &Env<'_>, msg: &Message, args: &str) -> anyhow::Result<Option<String>> {
    let (word, rest) = split_word(args);
    match word {
        "" => Ok(Some(list_orders(env, msg.chat.id).await)),
        "help" => Ok(Some(USAGE.to_string())),
        "stop" => Ok(Some(stop_numbered(env, msg.chat.id, rest.trim()).await)),
        provider if env.providers.get(provider).is_some() => {
            track_order(env, msg, OrderRef::new(provider, "")).await
        }
        link => match url::Url::parse(link)
            .ok()
            .and_then(|url| env.providers.detect(&url))
        {
            Some((_, order)) => track_order(env, msg, order).await,
            None => Ok(Some(format!("that isn't a delivery link.\n\n{USAGE}"))),
        },
    }
}

/// Starts following `order` (or, when it has no id yet, the provider's
/// orders in progress) in the message's chat. Returns the reply to send, if
/// any; a followed order's card is the reply otherwise.
async fn track_order(
    env: &Env<'_>,
    msg: &Message,
    order: OrderRef,
) -> anyhow::Result<Option<String>> {
    let Some(provider) = env.providers.get(&order.provider) else {
        return Ok(Some("that provider isn't configured".to_string()));
    };
    let Some(account) = env.account(provider.id()).await? else {
        return Ok(Some(format!(
            "not logged in to {}. To log in:\n{}",
            provider.display_name(),
            provider.login_help()
        )));
    };

    let orders = if order.is_unresolved() {
        match provider.discover(&account).await {
            Ok(found) => {
                env.save_session(provider.id(), found.session).await;
                if found.value.is_empty() {
                    return Ok(Some(format!(
                        "no {} orders are in progress",
                        provider.display_name()
                    )));
                }
                found.value
            }
            Err(error) => return Ok(Some(discover_failure(provider.as_ref(), &error))),
        }
    } else {
        vec![order]
    };

    let tracked: Vec<OrderRef> = repo::active_orders_in_chat(&env.ctx.db, msg.chat.id)
        .await?
        .iter()
        .filter_map(|row| serde_json::from_str(&row.order_ref).ok())
        .collect();
    let mut started = 0;
    for order in orders {
        if tracked.iter().any(|known| known.same_order(&order)) {
            continue;
        }
        start(env, msg, &order).await?;
        started += 1;
    }
    Ok((started == 0).then(|| "already following that".to_string()))
}

/// Stores the order, polls it once, and makes sure it has a card.
async fn start(env: &Env<'_>, msg: &Message, order: &OrderRef) -> anyhow::Result<()> {
    let now = Utc::now();
    let requested_by = msg.from.as_ref().map_or(UserId(0), |user| user.id);
    let row = repo::insert_order(
        &env.ctx.db,
        NewOrder {
            provider: &order.provider,
            order_ref: &serde_json::to_string(order)?,
            chat: msg.chat.id,
            requested_by,
            now,
            first_poll_at: now + FIRST_POLL_DELAY,
        },
    )
    .await?;
    poll::poll_once(env, row.clone()).await;

    // The first poll failed before posting a card: post a placeholder the
    // poller fills in.
    let row = repo::find_order(&env.ctx.db, row.id).await?.unwrap_or(row);
    if row.message_id.is_none() && row.finished_at.is_none() {
        poll::show_card(env, &row, &OrderSnapshot::new(OrderStatus::Unknown), false).await;
    }
    Ok(())
}

fn discover_failure(provider: &dyn Provider, error: &FetchError) -> String {
    match error {
        FetchError::NeedsLogin(_) => format!(
            "the {} login expired. To log in again:\n{}",
            provider.display_name(),
            provider.login_help()
        ),
        FetchError::Unsupported(reason) => reason.clone(),
        other => format!(
            "couldn't list your {} orders: {other}",
            provider.display_name()
        ),
    }
}

async fn list_orders(env: &Env<'_>, chat: ChatId) -> String {
    let orders = match repo::active_orders_in_chat(&env.ctx.db, chat).await {
        Ok(orders) => orders,
        Err(error) => {
            tracing::warn!(%error, "couldn't list orders");
            return "couldn't read the orders being followed".to_string();
        }
    };
    if orders.is_empty() {
        return "no orders are being followed here".to_string();
    }
    let mut lines = vec!["Following:".to_string()];
    for (index, order) in orders.iter().enumerate() {
        let status = order
            .status
            .as_deref()
            .and_then(|name| serde_json::from_value::<OrderStatus>(name.into()).ok())
            .map_or("…", OrderStatus::label);
        lines.push(format!(
            "{}. {} — {status}",
            index + 1,
            env.provider_name(&order.provider)
        ));
    }
    lines.push("\n/track stop <n> to stop one".to_string());
    lines.join("\n")
}

async fn stop_numbered(env: &Env<'_>, chat: ChatId, which: &str) -> String {
    let Ok(index) = which.parse::<usize>() else {
        return "which one? /track stop <n>".to_string();
    };
    let orders = match repo::active_orders_in_chat(&env.ctx.db, chat).await {
        Ok(orders) => orders,
        Err(error) => {
            tracing::warn!(%error, "couldn't read orders to stop");
            return "couldn't read the orders being followed".to_string();
        }
    };
    match index.checked_sub(1).and_then(|i| orders.get(i)) {
        Some(order) => stop(env, order).await,
        None => format!("there's no order {index}"),
    }
}

/// Stops following an order: no more polls, no live location, no buttons.
async fn stop(env: &Env<'_>, row: &crate::db::entities::delivery_orders::Model) -> String {
    if let Err(error) = repo::finish(&env.ctx.db, row.id, Utc::now()).await {
        tracing::warn!(%error, "couldn't stop an order");
        return "couldn't stop it".to_string();
    }
    poll::stop_live_location(env, row).await;
    if let Some(card) = row.message_id {
        let _ = env
            .bot
            .edit_message_reply_markup(ChatId(row.chat_id), MessageId(card))
            .reply_markup(InlineKeyboardMarkup::new(Vec::<Vec<_>>::new()))
            .await;
    }
    "stopped following it".to_string()
}

// --- Buttons
// ------------------------------------------------------------------

async fn press(env: &Env<'_>, query: &CallbackQuery, button: Button, order_id: i32) -> String {
    let row = match repo::find_order(&env.ctx.db, order_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return "that order is gone".to_string(),
        Err(error) => {
            tracing::warn!(%error, "couldn't read an order");
            return "couldn't read the order".to_string();
        }
    };
    // A button only acts on the card in its own chat.
    if query.message.as_ref().map(|message| message.chat().id.0) != Some(row.chat_id) {
        return String::new();
    }
    if row.finished_at.is_some() {
        return "no longer following this order".to_string();
    }
    match button {
        Button::Refresh => {
            poll::poll_once(env, row).await;
            "refreshed".to_string()
        }
        Button::Rider => poll::toggle_live_location(env, &row).await,
        Button::Stop => stop(env, &row).await,
    }
}

// --- /deliveries
// --------------------------------------------------------------

async fn deliveries(env: &Env<'_>, msg: &Message, args: &str) -> String {
    let (word, rest) = split_word(args);
    match word {
        "" | "help" => USAGE.to_string(),
        "accounts" => accounts(env).await,
        "login" => login(env, msg, rest).await,
        "logout" => match split_word(rest).0 {
            "" => "which provider? /deliveries logout <provider>".to_string(),
            provider => match repo::delete_account(&env.ctx.db, provider).await {
                Ok(()) => format!("logged out of {}", env.provider_name(provider)),
                Err(error) => {
                    tracing::warn!(%error, "couldn't log out");
                    "couldn't log out".to_string()
                }
            },
        },
        other => format!("unknown: {other}\n\n{USAGE}"),
    }
}

async fn accounts(env: &Env<'_>) -> String {
    let mut lines = Vec::new();
    for provider in env.providers.iter() {
        let state = match env.account(provider.id()).await {
            Ok(Some(account)) if account.is_expired(Utc::now()) => "⚠️ login expired",
            Ok(Some(_)) => "✅ logged in",
            Ok(None) => "⬜ not logged in",
            Err(_) => "⚠️ error",
        };
        lines.push(format!("{}: {state}", provider.display_name()));
    }
    lines.join("\n")
}

/// `login <provider> curl <command>` or `login <provider> token <token>
/// [device-id]`. Logins are secrets: only taken in a private chat, and the
/// message carrying one is deleted.
async fn login(env: &Env<'_>, msg: &Message, args: &str) -> String {
    let _ = env.bot.delete_message(msg.chat.id, msg.id).await;
    if !msg.chat.is_private() {
        return "send logins in a private chat with me (I deleted that message; if it's still \
                there, delete it and log in again)"
            .to_string();
    }

    let (provider_id, rest) = split_word(args);
    let Some(provider) = env.providers.get(provider_id) else {
        return format!("usage: /deliveries login <provider> curl|token …\n\n{USAGE}");
    };
    let (method, rest) = split_word(rest);
    let account = match method {
        "curl" => curl::parse(rest)
            .map_err(|error| error.to_string())
            .and_then(|request| provider.account_from_session(request.session)),
        "token" => token_account(provider.id(), rest),
        _ => Err(provider.login_help()),
    };
    match account {
        Ok(account) => verify_and_store(env, provider.as_ref(), account).await,
        Err(reason) => reason,
    }
}

fn token_account(provider: &str, args: &str) -> Result<Account, String> {
    let mut words = args.split_whitespace();
    let token = words
        .next()
        .ok_or("usage: /deliveries login <provider> token <access-token> [device-id]")?;
    Ok(Account {
        provider: provider.to_string(),
        access_token: token.to_string().into(),
        refresh_token: None,
        device_uuid: words.next().map_or_else(default_device_id, str::to_string),
        session: None,
        expires_at: None,
    })
}

/// Checks the login by listing the orders in progress (where the provider
/// can), then stores it.
async fn verify_and_store(env: &Env<'_>, provider: &dyn Provider, mut account: Account) -> String {
    let in_progress = match provider.discover(&account).await {
        Ok(found) => {
            if found.session.is_some() {
                account.session = found.session;
            }
            Some(found.value.len())
        }
        Err(FetchError::Unsupported(_)) => None,
        Err(error) => return format!("that login didn't work: {error}"),
    };

    let session = account.session.as_ref().map(|session| session.to_json());
    let stored = repo::upsert_account(
        &env.ctx.db,
        NewAccount {
            provider: provider.id(),
            access_token: account.access_token.expose(),
            refresh_token: account
                .refresh_token
                .as_ref()
                .map(|token| token.expose().as_str()),
            device_uuid: &account.device_uuid,
            session: session.as_deref(),
            expires_at: account.expires_at,
        },
        Utc::now(),
    )
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "couldn't store a login");
        return "couldn't store the login".to_string();
    }

    let name = provider.display_name();
    match in_progress {
        Some(0) => format!("✅ logged in to {name}; no orders in progress"),
        Some(count) => format!(
            "✅ logged in to {name}; {count} order(s) in progress. /track {} to follow them",
            provider.id()
        ),
        None => format!("✅ logged in to {name}"),
    }
}

/// The text of a login file, as `/deliveries` arguments: the caption's
/// `login <provider> curl` followed by the file's command.
async fn login_file(env: &Env<'_>, msg: &Message) -> Result<String, String> {
    let document = msg.document().ok_or("no file")?;
    let caption = msg.caption().unwrap_or_default();
    let (_, args) = split_word(caption);
    if document.file.size > MAX_LOGIN_FILE {
        return Err("that file is too big for a login".to_string());
    }
    let file = env
        .bot
        .get_file(document.file.id.clone())
        .await
        .map_err(|_| "couldn't read the file".to_string())?;
    let mut data = Vec::new();
    env.bot
        .download_file(&file.path, &mut data)
        .await
        .map_err(|_| "couldn't download the file".to_string())?;
    let text = String::from_utf8(data).map_err(|_| "the file isn't text".to_string())?;
    Ok(format!("{} {text}", args.trim()))
}

/// A stable-enough install id when the user doesn't supply one.
fn default_device_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("assistant-bot-{nanos:x}")
}

/// The first word and the (untrimmed) rest, which keeps a pasted command's
/// line breaks.
fn split_word(text: &str) -> (&str, &str) {
    let text = text.trim_start();
    match text.find(char::is_whitespace) {
        Some(end) => (&text[..end], &text[end..]),
        None => (text, ""),
    }
}

async fn reply_text(bot: &AssistantBot, msg: &Message, text: &str) -> HandlerResult {
    bot.send_message(msg.chat.id, text)
        .reply_parameters(ReplyParameters::new(msg.id).allow_sending_without_reply())
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_split_keeping_the_rest_raw() {
        assert_eq!(split_word("  login blinkit"), ("login", " blinkit"));
        assert_eq!(
            split_word("curl 'x' \\\n -H 'a: 1'"),
            ("curl", " 'x' \\\n -H 'a: 1'")
        );
        assert_eq!(split_word(""), ("", ""));
    }

    #[test]
    fn a_token_login_needs_a_token() {
        assert!(token_account("zomato", "").is_err());
        let account = token_account("zomato", "abc dev1").unwrap();
        assert_eq!(account.access_token.expose(), "abc");
        assert_eq!(account.device_uuid, "dev1");
    }
}
