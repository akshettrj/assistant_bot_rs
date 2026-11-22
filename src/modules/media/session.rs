//! Panels' sessions: the file being worked on and its recipe, stored so that
//! a panel's buttons, which only carry the session's id, survive restarts.
//! No Telegram here.

use chrono::{DateTime, TimeDelta, Utc};
use sea_orm::{ConnectionTrait, DbErr};
use serde::{Deserialize, Serialize};
use teloxide::types::{ChatId, MessageId, UserId};

use super::image::{engine::Probe, picker::Picker, recipe::Recipe};
use crate::db::{entities::media_sessions, repositories::media_sessions as repository};

/// How long a panel works.
pub const LIFETIME: TimeDelta = TimeDelta::hours(48);

/// A Telegram file being worked on.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Input {
    /// To download it again.
    pub file_id: String,
    /// The cache's key.
    pub unique_id: String,
    pub name: Option<String>,
    /// Sent as a photo, which Telegram compressed.
    pub compressed: bool,
    pub probe: Probe,
}

/// What a session holds.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct State {
    /// One file for now; batches will hold several.
    pub inputs: Vec<Input>,
    pub recipe: Recipe,
    /// The crop picker, while it is open.
    #[serde(default)]
    pub picker: Option<Picker>,
}

impl State {
    pub fn new(input: Input) -> Self {
        Self {
            inputs: vec![input],
            recipe: Recipe::default(),
            picker: None,
        }
    }

    /// The file worked on.
    pub fn input(&self) -> &Input {
        &self.inputs[0]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: i32,
    pub chat: ChatId,
    /// The panel, once sent.
    pub message: Option<MessageId>,
    pub owner: UserId,
    pub state: State,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("this panel has expired: send the file again")]
    Expired,
    #[error("a stored panel can't be read: {0}")]
    Unreadable(#[from] serde_json::Error),
    #[error(transparent)]
    Db(#[from] DbErr),
}

/// A new session of `owner` in `chat`, valid for [`LIFETIME`] from `now`.
pub async fn open(
    db: &impl ConnectionTrait,
    chat: ChatId,
    owner: UserId,
    state: State,
    now: DateTime<Utc>,
) -> Result<Session, SessionError> {
    let json = serde_json::to_string(&state)?;
    let model = repository::insert(db, chat, owner, &json, now + LIFETIME).await?;
    Ok(Session {
        id: model.id,
        chat,
        message: None,
        owner,
        state,
    })
}

/// The session, unless it has expired by `now`.
pub async fn find(
    db: &impl ConnectionTrait,
    id: i32,
    now: DateTime<Utc>,
) -> Result<Session, SessionError> {
    let model = repository::find(db, id, now)
        .await?
        .ok_or(SessionError::Expired)?;
    from_model(model)
}

fn from_model(model: media_sessions::Model) -> Result<Session, SessionError> {
    Ok(Session {
        id: model.id,
        chat: ChatId(model.chat_id),
        message: model.message_id.map(MessageId),
        owner: UserId(model.owner_id as u64),
        state: serde_json::from_str(&model.json)?,
    })
}

/// Stores the session's state.
pub async fn save(db: &impl ConnectionTrait, session: &Session) -> Result<(), SessionError> {
    let json = serde_json::to_string(&session.state)?;
    repository::update_json(db, session.id, &json).await?;
    Ok(())
}

/// Remembers the panel showing the session.
pub async fn shown_on(
    db: &impl ConnectionTrait,
    id: i32,
    message: MessageId,
) -> Result<(), SessionError> {
    Ok(repository::set_message(db, id, message).await?)
}

pub async fn close(db: &impl ConnectionTrait, id: i32) -> Result<(), SessionError> {
    Ok(repository::delete(db, id).await?)
}

/// Deletes the sessions expired by `now`, returning how many there were.
pub async fn purge(db: &impl ConnectionTrait, now: DateTime<Utc>) -> Result<u64, SessionError> {
    Ok(repository::delete_expired(db, now).await?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        db::test_support::memory_db,
        modules::media::image::{format::ImageFormat, geometry::Size, grammar::parse},
    };

    pub(crate) fn input() -> Input {
        Input {
            file_id: "file".into(),
            unique_id: "unique".into(),
            name: Some("IMG_0042.HEIC".into()),
            compressed: false,
            probe: Probe {
                format: ImageFormat::Heic,
                size: Size::new(4032, 3024),
                frames: 1,
                has_icc: true,
                has_exif: true,
                bytes: 2_200_000,
            },
        }
    }

    #[tokio::test]
    async fn sessions_keep_their_recipe() {
        let db = memory_db().await;
        let now = Utc::now();
        let mut session = open(&db, ChatId(7), UserId(7), State::new(input()), now)
            .await
            .unwrap();
        shown_on(&db, session.id, MessageId(3)).await.unwrap();
        session.state.recipe = parse("crop 1:1 smart webp").unwrap();
        save(&db, &session).await.unwrap();

        let found = find(&db, session.id, now).await.unwrap();
        assert_eq!(found.message, Some(MessageId(3)));
        assert_eq!(found.state, session.state);

        let later = now + LIFETIME + TimeDelta::seconds(1);
        assert!(matches!(
            find(&db, session.id, later).await,
            Err(SessionError::Expired)
        ));
        assert_eq!(purge(&db, later).await.unwrap(), 1);
    }
}
