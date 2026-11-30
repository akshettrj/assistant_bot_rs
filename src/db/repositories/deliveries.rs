//! The deliveries module's tracked orders and provider accounts.

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{Set, Unchanged},
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder,
};
use teloxide::types::{ChatId, MessageId, UserId};

use super::to_db_id;
use crate::db::entities::{
    delivery_accounts, delivery_orders,
    prelude::{DeliveryAccounts, DeliveryOrders},
};

// --- Orders ---------------------------------------------------------------

/// An order to start tracking.
pub struct NewOrder<'a> {
    pub provider: &'a str,
    /// The order ref, as JSON.
    pub order_ref: &'a str,
    pub chat: ChatId,
    pub requested_by: UserId,
    pub now: DateTime<Utc>,
    /// When the poller first picks it up (the caller usually polls it itself
    /// first, so this is a little later than `now`).
    pub first_poll_at: DateTime<Utc>,
}

/// Starts tracking an order.
pub async fn insert_order(
    db: &impl ConnectionTrait,
    order: NewOrder<'_>,
) -> Result<delivery_orders::Model, DbErr> {
    delivery_orders::ActiveModel {
        provider: Set(order.provider.to_string()),
        order_ref: Set(order.order_ref.to_string()),
        chat_id: Set(order.chat.0),
        message_id: Set(None),
        card_is_photo: Set(false),
        map_key: Set(None),
        map_updated_at: Set(None),
        location_message_id: Set(None),
        requested_by: Set(to_db_id(order.requested_by)?),
        status: Set(None),
        snapshot: Set(None),
        next_poll_at: Set(order.first_poll_at),
        created_at: Set(order.now),
        finished_at: Set(None),
        ..Default::default()
    }
    .insert(db)
    .await
}

pub async fn find_order(
    db: &impl ConnectionTrait,
    id: i32,
) -> Result<Option<delivery_orders::Model>, DbErr> {
    DeliveryOrders::find_by_id(id).one(db).await
}

/// Remembers the card showing the order, and whether it's a map photo.
pub async fn set_card(
    db: &impl ConnectionTrait,
    id: i32,
    message: MessageId,
    is_photo: bool,
) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        message_id: Set(Some(message.0)),
        card_is_photo: Set(is_photo),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Remembers what the card's map shows and when it was drawn.
pub async fn set_map(
    db: &impl ConnectionTrait,
    id: i32,
    key: &str,
    at: DateTime<Utc>,
) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        map_key: Set(Some(key.to_string())),
        map_updated_at: Set(Some(at)),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Remembers (or forgets) the rider's live location message.
pub async fn set_location_message(
    db: &impl ConnectionTrait,
    id: i32,
    message: Option<MessageId>,
) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        location_message_id: Set(message.map(|message| message.0)),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Stores the latest snapshot and when to poll next.
pub async fn update_snapshot(
    db: &impl ConnectionTrait,
    id: i32,
    status: &str,
    snapshot: &str,
    next_poll_at: DateTime<Utc>,
) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        status: Set(Some(status.to_string())),
        snapshot: Set(Some(snapshot.to_string())),
        next_poll_at: Set(next_poll_at),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Postpones the next poll, e.g. after a failure.
pub async fn set_next_poll(
    db: &impl ConnectionTrait,
    id: i32,
    next_poll_at: DateTime<Utc>,
) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        next_poll_at: Set(next_poll_at),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Marks an order as no longer tracked.
pub async fn finish(db: &impl ConnectionTrait, id: i32, now: DateTime<Utc>) -> Result<(), DbErr> {
    delivery_orders::ActiveModel {
        id: Unchanged(id),
        finished_at: Set(Some(now)),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// The orders still being tracked, most recent first.
pub async fn active_orders(
    db: &impl ConnectionTrait,
) -> Result<Vec<delivery_orders::Model>, DbErr> {
    DeliveryOrders::find()
        .filter(delivery_orders::Column::FinishedAt.is_null())
        .order_by_desc(delivery_orders::Column::CreatedAt)
        .all(db)
        .await
}

/// The tracked orders in `chat`, most recent first.
pub async fn active_orders_in_chat(
    db: &impl ConnectionTrait,
    chat: ChatId,
) -> Result<Vec<delivery_orders::Model>, DbErr> {
    DeliveryOrders::find()
        .filter(delivery_orders::Column::FinishedAt.is_null())
        .filter(delivery_orders::Column::ChatId.eq(chat.0))
        .order_by_desc(delivery_orders::Column::CreatedAt)
        .all(db)
        .await
}

/// The tracked orders due for a poll by `now`.
pub async fn due_orders(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
) -> Result<Vec<delivery_orders::Model>, DbErr> {
    DeliveryOrders::find()
        .filter(delivery_orders::Column::FinishedAt.is_null())
        .filter(delivery_orders::Column::NextPollAt.lte(now))
        .all(db)
        .await
}

/// Deletes finished orders older than `before`, returning how many.
pub async fn delete_old_finished(
    db: &impl ConnectionTrait,
    before: DateTime<Utc>,
) -> Result<u64, DbErr> {
    let result = DeliveryOrders::delete_many()
        .filter(delivery_orders::Column::FinishedAt.is_not_null())
        .filter(delivery_orders::Column::FinishedAt.lte(before))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

// --- Accounts -------------------------------------------------------------

/// A provider login to store.
pub struct NewAccount<'a> {
    pub provider: &'a str,
    pub access_token: &'a str,
    pub refresh_token: Option<&'a str>,
    pub device_uuid: &'a str,
    /// The browser session, as JSON.
    pub session: Option<&'a str>,
    pub expires_at: Option<DateTime<Utc>>,
}

pub async fn find_account(
    db: &impl ConnectionTrait,
    provider: &str,
) -> Result<Option<delivery_accounts::Model>, DbErr> {
    DeliveryAccounts::find_by_id(provider.to_string())
        .one(db)
        .await
}

/// Stores or replaces the account for a provider.
pub async fn upsert_account(
    db: &impl ConnectionTrait,
    account: NewAccount<'_>,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    let model = delivery_accounts::ActiveModel {
        provider: Set(account.provider.to_string()),
        access_token: Set(account.access_token.to_string()),
        refresh_token: Set(account.refresh_token.map(str::to_string)),
        device_uuid: Set(account.device_uuid.to_string()),
        session: Set(account.session.map(str::to_string)),
        expires_at: Set(account.expires_at),
        updated_at: Set(now),
    };
    if find_account(db, account.provider).await?.is_some() {
        model.update(db).await?;
    } else {
        model.insert(db).await?;
    }
    Ok(())
}

/// Replaces an account's browser session, e.g. with refreshed cookies.
pub async fn update_session(
    db: &impl ConnectionTrait,
    provider: &str,
    session: &str,
    now: DateTime<Utc>,
) -> Result<(), DbErr> {
    delivery_accounts::ActiveModel {
        provider: Unchanged(provider.to_string()),
        session: Set(Some(session.to_string())),
        updated_at: Set(now),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

pub async fn delete_account(db: &impl ConnectionTrait, provider: &str) -> Result<(), DbErr> {
    DeliveryAccounts::delete_by_id(provider.to_string())
        .exec(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::db::test_support::memory_db;

    #[tokio::test]
    async fn orders_are_tracked_polled_and_finished() {
        let db = memory_db().await;
        let now = Utc::now();
        let order = insert_order(
            &db,
            NewOrder {
                provider: "blinkit",
                order_ref: "{}",
                chat: ChatId(7),
                requested_by: UserId(7),
                now,
                first_poll_at: now,
            },
        )
        .await
        .unwrap();
        set_card(&db, order.id, MessageId(3), true).await.unwrap();
        set_map(&db, order.id, "k", now).await.unwrap();
        set_location_message(&db, order.id, Some(MessageId(4)))
            .await
            .unwrap();

        let stored = find_order(&db, order.id).await.unwrap().unwrap();
        assert_eq!(stored.message_id, Some(3));
        assert!(stored.card_is_photo);
        assert_eq!(stored.map_key.as_deref(), Some("k"));
        assert_eq!(stored.location_message_id, Some(4));

        // Due now; a poll pushes the next one forward.
        assert_eq!(due_orders(&db, now).await.unwrap().len(), 1);
        update_snapshot(
            &db,
            order.id,
            "preparing",
            "{}",
            now + TimeDelta::seconds(30),
        )
        .await
        .unwrap();
        assert!(due_orders(&db, now).await.unwrap().is_empty());
        set_next_poll(&db, order.id, now).await.unwrap();
        assert_eq!(due_orders(&db, now).await.unwrap().len(), 1);

        assert_eq!(
            active_orders_in_chat(&db, ChatId(7)).await.unwrap().len(),
            1
        );
        finish(&db, order.id, now).await.unwrap();
        assert!(active_orders(&db).await.unwrap().is_empty());
        assert_eq!(
            delete_old_finished(&db, now + TimeDelta::seconds(1))
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn accounts_are_upserted_and_their_session_refreshed() {
        let db = memory_db().await;
        let now = Utc::now();
        let account = |token| NewAccount {
            provider: "blinkit",
            access_token: token,
            refresh_token: None,
            device_uuid: "device",
            session: Some("{\"cookie\":\"a=1\"}"),
            expires_at: None,
        };
        upsert_account(&db, account("token1"), now).await.unwrap();
        upsert_account(&db, account("token2"), now).await.unwrap();
        update_session(&db, "blinkit", "{\"cookie\":\"a=2\"}", now)
            .await
            .unwrap();

        let stored = find_account(&db, "blinkit").await.unwrap().unwrap();
        assert_eq!(stored.access_token, "token2");
        assert_eq!(stored.session.as_deref(), Some("{\"cookie\":\"a=2\"}"));

        delete_account(&db, "blinkit").await.unwrap();
        assert!(find_account(&db, "blinkit").await.unwrap().is_none());
    }
}
