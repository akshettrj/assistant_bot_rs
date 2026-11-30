//! The poller: fetching due orders, keeping each order's card (a map photo
//! or a text message) current, announcing changes, and moving the rider's
//! live location.

use std::{sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{
        InputFile, InputMedia, InputMediaPhoto, LivePeriod, MessageId, ParseMode, ReplyParameters,
    },
};

use super::{
    DeliveriesState, Env, card, map,
    model::{OrderEvent, OrderRef, OrderSnapshot, OrderStatus, events},
    provider::FetchError,
};
use crate::{
    bot::AssistantBot,
    context::AppContext,
    db::{entities::delivery_orders, repositories::deliveries as repo},
    settings::SnapshotExt,
};

/// How often the poller wakes; per-order cadence is enforced by `next_poll_at`.
const TICK: Duration = Duration::from_secs(10);
/// How long finished orders are kept before pruning.
const KEEP_FINISHED: TimeDelta = TimeDelta::days(30);
/// How long a shared live location lasts (Telegram's maximum is a day).
const LIVE_PERIOD_SECS: u32 = 60 * 60;

pub(super) async fn run_poller(
    bot: AssistantBot,
    ctx: Arc<AppContext>,
    state: Arc<DeliveriesState>,
) {
    let mut ticker = tokio::time::interval(TICK);
    loop {
        ticker.tick().await;
        if !ctx.settings.current().is_enabled(super::ID) {
            continue;
        }
        let env = Env::new(&ctx, &bot, &state);
        let now = Utc::now();
        match repo::due_orders(&ctx.db, now).await {
            Ok(orders) => {
                for row in orders {
                    poll_once(&env, row).await;
                }
            }
            Err(error) => tracing::warn!(%error, "couldn't read due orders"),
        }
        if let Err(error) = repo::delete_old_finished(&ctx.db, now - KEEP_FINISHED).await {
            tracing::warn!(%error, "couldn't prune finished orders");
        }
    }
}

/// Fetches one order, updates its card, sends any events, moves the live
/// location, and schedules or ends tracking.
pub(super) async fn poll_once(env: &Env<'_>, row: delivery_orders::Model) {
    let now = Utc::now();
    let limit = TimeDelta::from_std(env.settings.max_tracking()).unwrap_or(TimeDelta::MAX);
    if now - row.created_at > limit {
        finish_with_note(
            env,
            &row,
            "stopped following this order (tracking limit reached)",
        )
        .await;
        return;
    }

    let Some(provider) = env.providers.get(&row.provider) else {
        tracing::warn!(
            provider = row.provider,
            "no such provider for a tracked order"
        );
        return;
    };
    let order: OrderRef = match serde_json::from_str(&row.order_ref) {
        Ok(order) => order,
        Err(error) => {
            tracing::warn!(%error, "corrupt order ref; stopping");
            let _ = repo::finish(&env.ctx.db, row.id, now).await;
            return;
        }
    };
    let account = match env.account(&row.provider).await {
        Ok(Some(account)) => account,
        Ok(None) => {
            let note = format!(
                "stopped following this order: not logged in to {}",
                provider.display_name()
            );
            finish_with_note(env, &row, &note).await;
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "couldn't read the account");
            return;
        }
    };

    match provider.fetch(&order, &account).await {
        Ok(fetched) => {
            env.save_session(&row.provider, fetched.session).await;
            let mut snapshot = fetched.value;
            snapshot.promote_arriving(env.settings.arriving_within_minutes());
            record(env, &row, snapshot, now).await;
        }
        Err(error) if error.needs_login() => {
            let note = format!(
                "stopped following this order: the {} login expired. Log in again:\n{}",
                provider.display_name(),
                provider.login_help()
            );
            finish_with_note(env, &row, &note).await;
        }
        Err(FetchError::Gone) => {
            finish_with_note(env, &row, "this order is no longer available").await;
        }
        Err(error) => {
            tracing::debug!(provider = row.provider, %error, "a poll failed; backing off");
            let next = now + TimeDelta::from_std(env.settings.poll_max()).unwrap_or(TimeDelta::MAX);
            if let Err(error) = repo::set_next_poll(&env.ctx.db, row.id, next).await {
                tracing::warn!(%error, "couldn't postpone a poll");
            }
        }
    }
}

/// Shows and stores a fresh snapshot.
async fn record(
    env: &Env<'_>,
    row: &delivery_orders::Model,
    snapshot: OrderSnapshot,
    now: DateTime<Utc>,
) {
    let previous: Option<OrderSnapshot> = row
        .snapshot
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok());

    show_card(env, row, &snapshot, previous.as_ref() == Some(&snapshot)).await;
    // The first snapshot's state is on the card; only changes are announced.
    if let Some(previous) = &previous {
        for event in events(Some(previous), &snapshot) {
            if let Some(text) = event_message(&event, &snapshot) {
                let _ = env.bot.send_message(ChatId(row.chat_id), text).await;
            }
        }
    }
    move_live_location(env, row, &snapshot).await;

    let interval = snapshot.poll_after_secs.map_or(TICK, Duration::from_secs);
    let next = now
        + TimeDelta::from_std(env.settings.clamp_poll(interval)).unwrap_or(TimeDelta::seconds(30));
    let json = serde_json::to_string(&snapshot).unwrap_or_default();
    if let Err(error) =
        repo::update_snapshot(&env.ctx.db, row.id, snapshot.status.name(), &json, next).await
    {
        tracing::warn!(%error, "couldn't store a snapshot");
    }
    if snapshot.is_final()
        && let Err(error) = repo::finish(&env.ctx.db, row.id, now).await
    {
        tracing::warn!(%error, "couldn't finish an order");
    }
}

async fn finish_with_note(env: &Env<'_>, row: &delivery_orders::Model, note: &str) {
    let _ = repo::finish(&env.ctx.db, row.id, Utc::now()).await;
    stop_live_location(env, row).await;
    let mut request = env
        .bot
        .send_message(ChatId(row.chat_id), format!("🛑 {note}"));
    if let Some(card) = row.message_id {
        request = request
            .reply_parameters(ReplyParameters::new(MessageId(card)).allow_sending_without_reply());
    }
    let _ = request.await;
}

fn event_message(event: &OrderEvent, snapshot: &OrderSnapshot) -> Option<String> {
    let eta = || {
        snapshot
            .eta
            .as_deref()
            .map(|eta| format!(" ({eta})"))
            .unwrap_or_default()
    };
    Some(match event {
        OrderEvent::RiderAssigned => {
            match snapshot.rider.as_ref().and_then(|r| r.name.as_deref()) {
                Some(name) => format!("🛵 {name} is your delivery partner"),
                None => "🛵 A delivery partner is assigned".to_string(),
            }
        }
        OrderEvent::Delivered => "✅ Delivered".to_string(),
        OrderEvent::Cancelled => "❌ Order cancelled".to_string(),
        OrderEvent::StatusChanged { to, .. } => match to {
            OrderStatus::PickedUp => format!("🛵 On the way{}", eta()),
            OrderStatus::Arriving => format!("🏠 Almost there{}", eta()),
            _ => return None,
        },
    })
}

// --- The card ---------------------------------------------------------------

/// How an edit of the card went.
enum Edit {
    Done,
    /// The card is gone or can't be edited; post a new one.
    Gone,
    Failed,
}

fn edit_outcome<T>(result: Result<T, RequestError>) -> Edit {
    match result {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => Edit::Done,
        Err(RequestError::Api(
            ApiError::MessageToEditNotFound
            | ApiError::MessageCantBeEdited
            | ApiError::MessageIdInvalid,
        )) => Edit::Gone,
        Err(error) => {
            tracing::warn!(%error, "couldn't update an order card");
            Edit::Failed
        }
    }
}

/// Brings the order's card up to date with `snapshot`: a map photo when
/// there's something to draw (redrawn when the positions move, at most every
/// `map_refresh`), a text message otherwise. `unchanged` skips the edit when
/// the snapshot is the same and the map needn't move.
pub(super) async fn show_card(
    env: &Env<'_>,
    row: &delivery_orders::Model,
    snapshot: &OrderSnapshot,
    unchanged: bool,
) {
    let chat = ChatId(row.chat_id);
    let name = env.provider_name(&row.provider);
    let keyboard = card::keyboard(row.id, snapshot, row.location_message_id.is_some());
    let map_key = snapshot.map_key().filter(|_| env.settings.map());
    let refresh = TimeDelta::from_std(env.settings.map_refresh()).unwrap_or(TimeDelta::MAX);
    let map_moved = map_key.is_some()
        && map_key != row.map_key
        && (snapshot.is_final()
            || row
                .map_updated_at
                .is_none_or(|drawn| Utc::now() - drawn >= refresh));

    let outcome = match row.message_id.map(MessageId) {
        None => Edit::Gone,
        Some(_) if unchanged && !map_moved => return,
        Some(message) if row.card_is_photo => {
            let png = match map_moved {
                true => render_map(env, snapshot).await,
                false => None,
            };
            let caption = card::caption(&name, snapshot);
            match png {
                Some(png) => {
                    let media = InputMediaPhoto::new(InputFile::memory(png).file_name("map.png"))
                        .caption(caption)
                        .parse_mode(ParseMode::Html);
                    let edit = env
                        .bot
                        .edit_message_media(chat, message, InputMedia::Photo(media))
                        .reply_markup(keyboard.clone())
                        .await;
                    let outcome = edit_outcome(edit);
                    if matches!(outcome, Edit::Done) {
                        remember_map(env, row, map_key.as_deref()).await;
                    }
                    outcome
                }
                None => edit_outcome(
                    env.bot
                        .edit_message_caption(chat, message)
                        .caption(caption)
                        .parse_mode(ParseMode::Html)
                        .reply_markup(keyboard.clone())
                        .await,
                ),
            }
        }
        // A text card whose order now has a map: replace it with a photo.
        Some(message) if map_key.is_some() => {
            if post_card(env, row, snapshot, &name, map_key.as_deref()).await {
                let _ = env.bot.delete_message(chat, message).await;
                return;
            }
            edit_text(env, chat, message, &name, snapshot, keyboard.clone()).await
        }
        Some(message) => edit_text(env, chat, message, &name, snapshot, keyboard.clone()).await,
    };
    if matches!(outcome, Edit::Gone) {
        post_card(env, row, snapshot, &name, map_key.as_deref()).await;
    }
}

async fn edit_text(
    env: &Env<'_>,
    chat: ChatId,
    message: MessageId,
    name: &str,
    snapshot: &OrderSnapshot,
    keyboard: teloxide::types::InlineKeyboardMarkup,
) -> Edit {
    edit_outcome(
        env.bot
            .edit_message_text(chat, message, card::text(name, snapshot))
            .parse_mode(ParseMode::Html)
            .reply_markup(keyboard)
            .await,
    )
}

/// Posts a new card (a map photo when `map_key` is set and the map draws,
/// text otherwise) and remembers it; returns whether one was posted.
async fn post_card(
    env: &Env<'_>,
    row: &delivery_orders::Model,
    snapshot: &OrderSnapshot,
    name: &str,
    map_key: Option<&str>,
) -> bool {
    let chat = ChatId(row.chat_id);
    let keyboard = card::keyboard(row.id, snapshot, row.location_message_id.is_some());
    let png = match map_key {
        Some(_) => render_map(env, snapshot).await,
        None => None,
    };
    let is_photo = png.is_some();
    let sent = match png {
        Some(png) => {
            env.bot
                .send_photo(chat, InputFile::memory(png).file_name("map.png"))
                .caption(card::caption(name, snapshot))
                .parse_mode(ParseMode::Html)
                .reply_markup(keyboard)
                .await
        }
        None => {
            env.bot
                .send_message(chat, card::text(name, snapshot))
                .parse_mode(ParseMode::Html)
                .reply_markup(keyboard)
                .await
        }
    };
    match sent {
        Ok(message) => {
            if let Err(error) = repo::set_card(&env.ctx.db, row.id, message.id, is_photo).await {
                tracing::warn!(%error, "couldn't remember an order card");
            }
            if is_photo {
                remember_map(env, row, map_key).await;
            }
            true
        }
        Err(error) => {
            tracing::warn!(%error, "couldn't post an order card");
            false
        }
    }
}

async fn render_map(env: &Env<'_>, snapshot: &OrderSnapshot) -> Option<Vec<u8>> {
    let tiles = env.state.tiles(env.settings.map_tiles());
    match map::render(tiles.as_ref(), snapshot).await {
        Ok(png) => Some(png),
        Err(error) => {
            tracing::debug!(%error, "no map for an order card");
            None
        }
    }
}

async fn remember_map(env: &Env<'_>, row: &delivery_orders::Model, key: Option<&str>) {
    if let Some(key) = key
        && let Err(error) = repo::set_map(&env.ctx.db, row.id, key, Utc::now()).await
    {
        tracing::warn!(%error, "couldn't remember an order map");
    }
}

// --- The rider's live location
// ------------------------------------------------

/// Starts or stops sharing the rider's live location under the card; returns
/// the toast to show.
pub(super) async fn toggle_live_location(env: &Env<'_>, row: &delivery_orders::Model) -> String {
    let chat = ChatId(row.chat_id);
    let snapshot: Option<OrderSnapshot> = row
        .snapshot
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok());

    let sharing = if row.location_message_id.is_some() {
        stop_live_location(env, row).await;
        false
    } else {
        let Some(at) = snapshot.as_ref().and_then(OrderSnapshot::rider_position) else {
            return "no rider position yet".to_string();
        };
        let mut request = env
            .bot
            .send_location(chat, at.lat, at.lon)
            .live_period(LivePeriod::from_u32(LIVE_PERIOD_SECS));
        if let Some(card) = row.message_id {
            request = request.reply_parameters(
                ReplyParameters::new(MessageId(card)).allow_sending_without_reply(),
            );
        }
        match request.await {
            Ok(message) => {
                let _ = repo::set_location_message(&env.ctx.db, row.id, Some(message.id)).await;
                true
            }
            Err(error) => {
                tracing::warn!(%error, "couldn't share the rider's location");
                return "couldn't share the location".to_string();
            }
        }
    };

    // Flip the card's button.
    if let (Some(card), Some(snapshot)) = (row.message_id, snapshot.as_ref()) {
        let _ = env
            .bot
            .edit_message_reply_markup(chat, MessageId(card))
            .reply_markup(card::keyboard(row.id, snapshot, sharing))
            .await;
    }
    match sharing {
        true => "sharing the rider's live location".to_string(),
        false => "stopped sharing the location".to_string(),
    }
}

/// Moves the shared live location to the rider's new position, and stops it
/// once the order is done.
async fn move_live_location(env: &Env<'_>, row: &delivery_orders::Model, snapshot: &OrderSnapshot) {
    let Some(message) = row.location_message_id.map(MessageId) else {
        return;
    };
    if snapshot.is_final() {
        stop_live_location(env, row).await;
        return;
    }
    let Some(at) = snapshot.rider_position() else {
        return;
    };
    let moved = env
        .bot
        .edit_message_live_location(ChatId(row.chat_id), message, at.lat, at.lon)
        .await;
    match moved {
        Ok(_) | Err(RequestError::Api(ApiError::MessageNotModified)) => {}
        // Expired or deleted: forget it, so the button offers it again.
        Err(error) => {
            tracing::debug!(%error, "the rider's live location ended");
            let _ = repo::set_location_message(&env.ctx.db, row.id, None).await;
        }
    }
}

pub(super) async fn stop_live_location(env: &Env<'_>, row: &delivery_orders::Model) {
    let Some(message) = row.location_message_id.map(MessageId) else {
        return;
    };
    let _ = env
        .bot
        .stop_message_live_location(ChatId(row.chat_id), message)
        .await;
    let _ = repo::set_location_message(&env.ctx.db, row.id, None).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modules::deliveries::model::Rider;

    #[test]
    fn changes_worth_a_message_are_announced() {
        let mut snapshot = OrderSnapshot::new(OrderStatus::Arriving)
            .with_eta(Some("Arriving in 2 minutes".to_string()));
        let arriving = OrderEvent::StatusChanged {
            from: OrderStatus::PickedUp,
            to: OrderStatus::Arriving,
        };
        assert_eq!(
            event_message(&arriving, &snapshot).as_deref(),
            Some("🏠 Almost there (Arriving in 2 minutes)")
        );
        let packing = OrderEvent::StatusChanged {
            from: OrderStatus::Placed,
            to: OrderStatus::Preparing,
        };
        assert!(event_message(&packing, &snapshot).is_none());

        snapshot.rider = Some(Rider {
            name: Some("Frank".to_string()),
            position: None,
        });
        assert!(
            event_message(&OrderEvent::RiderAssigned, &snapshot)
                .unwrap()
                .contains("Frank")
        );
    }
}
