//! The media module's panels.

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{Set, Unchanged},
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter,
};
use teloxide::types::{ChatId, MessageId, UserId};

use super::to_db_id;
use crate::db::entities::{media_sessions, prelude::MediaSessions};

pub async fn insert(
    db: &impl ConnectionTrait,
    chat: ChatId,
    owner: UserId,
    json: &str,
    expires_at: DateTime<Utc>,
) -> Result<media_sessions::Model, DbErr> {
    media_sessions::ActiveModel {
        chat_id: Set(chat.0),
        message_id: Set(None),
        owner_id: Set(to_db_id(owner)?),
        json: Set(json.to_string()),
        created_at: Set(Utc::now()),
        expires_at: Set(expires_at),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// The session, unless it has expired by `now`.
pub async fn find(
    db: &impl ConnectionTrait,
    id: i32,
    now: DateTime<Utc>,
) -> Result<Option<media_sessions::Model>, DbErr> {
    MediaSessions::find_by_id(id)
        .filter(media_sessions::Column::ExpiresAt.gt(now))
        .one(db)
        .await
}

pub async fn update_json(db: &impl ConnectionTrait, id: i32, json: &str) -> Result<(), DbErr> {
    media_sessions::ActiveModel {
        id: Unchanged(id),
        json: Set(json.to_string()),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Remembers the panel showing the session.
pub async fn set_message(
    db: &impl ConnectionTrait,
    id: i32,
    message: MessageId,
) -> Result<(), DbErr> {
    media_sessions::ActiveModel {
        id: Unchanged(id),
        message_id: Set(Some(message.0)),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

pub async fn delete(db: &impl ConnectionTrait, id: i32) -> Result<(), DbErr> {
    MediaSessions::delete_by_id(id).exec(db).await?;
    Ok(())
}

/// Deletes the sessions expired by `now`, returning how many there were.
pub async fn delete_expired(db: &impl ConnectionTrait, now: DateTime<Utc>) -> Result<u64, DbErr> {
    let result = MediaSessions::delete_many()
        .filter(media_sessions::Column::ExpiresAt.lte(now))
        .exec(db)
        .await?;
    Ok(result.rows_affected)
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::db::test_support::memory_db;

    #[tokio::test]
    async fn sessions_expire() {
        let db = memory_db().await;
        let now = Utc::now();
        let session = insert(&db, ChatId(5), UserId(5), "{}", now + TimeDelta::hours(1))
            .await
            .unwrap();
        set_message(&db, session.id, MessageId(9)).await.unwrap();
        update_json(&db, session.id, "{\"a\":1}").await.unwrap();

        let found = find(&db, session.id, now).await.unwrap().unwrap();
        assert_eq!(
            (found.message_id, found.json.as_str()),
            (Some(9), "{\"a\":1}")
        );

        let later = now + TimeDelta::hours(2);
        assert_eq!(find(&db, session.id, later).await.unwrap(), None);
        assert_eq!(delete_expired(&db, later).await.unwrap(), 1);
        assert_eq!(delete_expired(&db, later).await.unwrap(), 0);
    }
}
