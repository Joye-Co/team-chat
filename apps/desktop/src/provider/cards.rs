//! Cards for [`super::CoreProvider`]: an in-memory cache of card messages,
//! their presses, my press state and card images.
//!
//! Views read cards on every frame, so nothing here waits for the network
//! and repeated reads hit memory, not SQLite:
//! - Cards are refreshed from the messages the timeline reads
//!   ([`CardCache::remember`]). The `Arc` of a card stays the same while the
//!   card does not change.
//! - Presses come from the store's `card_actions` table once per message and
//!   are dropped from the cache when a `card.actioned` event arrives.
//! - Action labels of every card version seen are kept, so a press line can
//!   name a button the bot removed after the press.
//! - My press is an outbox row (`card_action`). While the row is queued the
//!   press shows as sending; a refusal is kept in memory and the row is
//!   removed, so failed presses do not pile up in the outbox.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use chat_core::{
    Client, OutboxState,
    proto::{self, ErrorCode},
};

use crate::data::{CardPress, CardPressError, CardPressPhase, CardPressState, card::Card};

/// Entries kept before a cache is cleared (it refills from the store).
const MAX_ENTRIES: usize = 5000;
/// Largest card image downloaded for the preview.
const MAX_IMAGE_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Default)]
pub struct CardCache {
    inner: Mutex<Inner>,
    /// File id -> image state; shared with download tasks.
    images: Arc<Mutex<HashMap<String, Image>>>,
}

#[derive(Default)]
struct Inner {
    /// Message id -> (topic id, card (`None`: not a card message)).
    /// Keeping `topic_id` inline guarantees `forget_topic` never loses track of
    /// cached cards across `bound()` evictions.
    cards: HashMap<String, (Option<String>, Option<Arc<Card>>)>,
    /// Topic id -> last store revision already invalidated via `forget_topic`.
    forgotten_rev: HashMap<String, u64>,
    /// Message id -> action id -> label, from every card version seen.
    labels: HashMap<String, HashMap<String, String>>,
    presses: HashMap<String, Arc<Vec<CardPress>>>,
    /// Message id -> my latest press.
    mine: HashMap<String, MyPress>,
}

struct MyPress {
    action_id: String,
    outbox_id: String,
    failed: Option<CardPressError>,
}

enum Image {
    Loading,
    /// The local copy and the file's record (name, size, size in pixels, hash).
    Ready(PathBuf, Box<proto::FileRef>),
    Failed,
}

fn bound<K, V>(map: &mut HashMap<K, V>) {
    if map.len() >= MAX_ENTRIES {
        map.clear();
    }
}

impl Inner {
    fn put_card(
        &mut self,
        message_id: &str,
        topic_id: Option<&str>,
        card: Option<&Card>,
    ) -> Option<Arc<Card>> {
        let card = card.map(|c| {
            if let Some(actions) = &c.actions {
                let labels = self.labels.entry(message_id.to_string()).or_default();
                for a in actions {
                    labels.insert(a.id.clone(), a.label.clone());
                }
            }
            match self.cards.get(message_id) {
                Some((_, Some(old))) if **old == *c => old.clone(),
                _ => Arc::new(c.clone()),
            }
        });
        bound(&mut self.cards);
        bound(&mut self.labels);
        self.cards.insert(
            message_id.to_string(),
            (topic_id.map(str::to_string), card.clone()),
        );
        card
    }
}

fn card_of(m: &proto::Message) -> Option<&Card> {
    if m.deleted_at().is_some() {
        None
    } else {
        m.card.as_ref()
    }
}

fn error_of(code: &str) -> CardPressError {
    match code {
        "not_found" | "invalid" => CardPressError::Gone,
        "forbidden" => CardPressError::Forbidden,
        _ => CardPressError::Other,
    }
}

impl CardCache {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.inner)
    }

    /// Forgets everything (sign-in or sign-out).
    pub fn clear(&self) {
        *self.lock() = Inner::default();
        lock(&self.images).clear();
    }

    /// Refreshes the cards of messages just read from the store.
    pub fn remember(&self, messages: &[proto::Message]) {
        let mut inner = self.lock();
        for m in messages.iter().filter(|m| !m.id.is_empty()) {
            inner.put_card(&m.id, Some(&m.topic_id), card_of(m));
        }
    }

    /// Messages of a topic changed in the store: drop cached v1 cards of `topic_id`
    /// once per `store_rev` (skipping in-memory `message.delta` ticks).
    pub fn forget_topic(&self, topic_id: &str, store_rev: Option<u64>) {
        let mut inner = self.lock();
        if let Some(rev) = store_rev {
            if inner.forgotten_rev.get(topic_id) == Some(&rev) {
                return;
            }
            bound(&mut inner.forgotten_rev);
            inner.forgotten_rev.insert(topic_id.to_string(), rev);
        } else {
            inner.forgotten_rev.remove(topic_id);
        }
        inner
            .cards
            .retain(|_, (tid, _)| tid.as_deref() != Some(topic_id));
    }

    pub fn card(&self, client: &Client, message_id: &str) -> Option<Arc<Card>> {
        if let Some((_, card)) = self.lock().cards.get(message_id) {
            return card.clone();
        }
        let message = client.store().message(message_id).ok().flatten();
        let mut inner = self.lock();
        inner.put_card(
            message_id,
            message.as_ref().map(|m| m.topic_id.as_str()),
            message.as_ref().and_then(card_of),
        )
    }

    pub fn presses(&self, client: &Client, message_id: &str) -> Vec<CardPress> {
        if let Some(p) = self.lock().presses.get(message_id) {
            return p.as_ref().clone();
        }
        let rows = client.card_actions(message_id).unwrap_or_default();
        let mut inner = self.lock();
        let labels = inner.labels.get(message_id);
        let mut presses: Vec<CardPress> = rows
            .into_iter()
            .map(|r| CardPress {
                label: labels.and_then(|l| l.get(&r.action_id)).cloned(),
                actor_id: r.actor_id,
                action_id: r.action_id,
                at: r.at.min(i64::MAX as u64) as i64,
            })
            .collect();
        presses.sort_by_key(|p| p.at);
        bound(&mut inner.presses);
        inner
            .presses
            .insert(message_id.to_string(), Arc::new(presses.clone()));
        presses
    }

    /// A `card.actioned` event for this message arrived. Returns true when it
    /// was my press, which is then answered.
    pub fn on_actioned(&self, message_id: &str, actor_is_me: bool, action_id: &str) -> bool {
        let mut inner = self.lock();
        inner.presses.remove(message_id);
        if actor_is_me
            && inner
                .mine
                .get(message_id)
                .is_some_and(|p| p.action_id == action_id && p.failed.is_none())
        {
            inner.mine.remove(message_id);
            return true;
        }
        false
    }

    pub fn press_state(&self, client: &Client, message_id: &str) -> Option<CardPressState> {
        let (action_id, outbox_id, failed) = {
            let inner = self.lock();
            let p = inner.mine.get(message_id)?;
            (p.action_id.clone(), p.outbox_id.clone(), p.failed)
        };
        if let Some(error) = failed {
            return Some(CardPressState {
                action_id,
                phase: CardPressPhase::Failed(error),
            });
        }
        match client.store().outbox_get(&outbox_id).ok().flatten() {
            Some(item) if item.state == OutboxState::Failed => {
                let error = error_of(item.last_error.as_deref().unwrap_or(""));
                Some(CardPressState {
                    action_id,
                    phase: CardPressPhase::Failed(error),
                })
            }
            Some(_) => Some(CardPressState {
                action_id,
                phase: CardPressPhase::Sending,
            }),
            None => {
                // Acked: the press went through.
                let mut inner = self.lock();
                if inner
                    .mine
                    .get(message_id)
                    .is_some_and(|p| p.outbox_id == outbox_id)
                {
                    inner.mine.remove(message_id);
                }
                None
            }
        }
    }

    /// Queues a press. A press of this card that is still queued wins; a
    /// refused one is replaced.
    pub fn press(&self, client: &Client, message_id: &str, action_id: &str) {
        if let Some(state) = self.press_state(client, message_id)
            && state.phase == CardPressPhase::Sending
        {
            return;
        }
        match client.card_action(message_id, action_id) {
            Ok(outbox_id) => {
                let mut inner = self.lock();
                bound(&mut inner.mine);
                inner.mine.insert(
                    message_id.to_string(),
                    MyPress {
                        action_id: action_id.to_string(),
                        outbox_id,
                        failed: None,
                    },
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "card press refused");
                self.lock().mine.insert(
                    message_id.to_string(),
                    MyPress {
                        action_id: action_id.to_string(),
                        outbox_id: String::new(),
                        failed: Some(CardPressError::Gone),
                    },
                );
            }
        }
    }

    /// The server refused the outbox row `outbox_id`. Returns true when it
    /// was a card press (the row is then removed and the error kept here).
    pub fn on_refused(&self, client: &Client, outbox_id: &str, code: ErrorCode) -> bool {
        let found = {
            let mut inner = self.lock();
            match inner.mine.values_mut().find(|p| p.outbox_id == outbox_id) {
                Some(p) => {
                    p.failed = Some(match code {
                        ErrorCode::NotFound | ErrorCode::Invalid => CardPressError::Gone,
                        ErrorCode::Forbidden => CardPressError::Forbidden,
                        _ => CardPressError::Other,
                    });
                    true
                }
                None => false,
            }
        };
        if found && let Err(e) = client.discard(outbox_id) {
            tracing::warn!(error = %e, "cannot drop a refused card press");
        }
        found
    }

    /// The local copy of a card image, or `None` while it downloads. Starts
    /// the download once; `done` runs on a core thread when it finishes.
    pub fn image(
        &self,
        client: &Arc<Client>,
        file_id: &str,
        done: impl FnOnce() + Send + 'static,
    ) -> Option<PathBuf> {
        {
            let mut images = lock(&self.images);
            match images.get(file_id) {
                Some(Image::Ready(path, _)) => return Some(path.clone()),
                Some(Image::Loading | Image::Failed) => return None,
                None => {}
            }
            bound(&mut images);
            images.insert(file_id.to_string(), Image::Loading);
        }
        let (c, id, images) = (client.clone(), file_id.to_string(), self.images.clone());
        client.spawn(async move {
            let image = match load_image(&c, &id).await {
                Ok((path, file)) => Image::Ready(path, Box::new(file)),
                Err(reason) => {
                    tracing::info!(reason, "card image not loaded");
                    Image::Failed
                }
            };
            lock(&images).insert(id, image);
            done();
        });
        None
    }

    /// The record of a card image once its local copy is there ([`Self::image`]), for the
    /// image viewer.
    pub fn image_file(&self, file_id: &str) -> Option<proto::FileRef> {
        match lock(&self.images).get(file_id) {
            Some(Image::Ready(_, file)) => Some(file.as_ref().clone()),
            _ => None,
        }
    }
}

/// True for a file record a recording tile can play.
fn playable(status: proto::FileStatus, mime: &str) -> bool {
    status == proto::FileStatus::Ready && mime.starts_with("video/")
}

/// The record of the recording a card names, when it is a ready video this account may read.
pub(super) async fn load_recording(
    client: &Client,
    file_id: &str,
) -> Result<proto::FileRef, crate::data::FileError> {
    let meta = client
        .http()
        .file_meta(file_id)
        .await
        .map_err(|_| crate::data::FileError::NotFound)?;
    if !playable(meta.status, &meta.mime) {
        return Err(crate::data::FileError::NotFound);
    }
    Ok(meta.to_file_ref())
}

/// Fetches the file record, checks that it is a ready image of a sane size,
/// and downloads it into the file cache (or finds it there).
async fn load_image(
    client: &Client,
    file_id: &str,
) -> Result<(PathBuf, proto::FileRef), &'static str> {
    let meta = client
        .http()
        .file_meta(file_id)
        .await
        .map_err(|_| "file record")?;
    if meta.status != proto::FileStatus::Ready
        || !meta.mime.starts_with("image/")
        || meta.size > MAX_IMAGE_BYTES
    {
        return Err("not a ready image");
    }
    let mut file = meta.to_file_ref();
    let path = match client.cached_file(&file) {
        Some(path) => path,
        None => client
            .download_file(file.clone(), chat_core::no_progress())
            .await
            .map_err(|_| "download task")?
            .map_err(|_| "download")?,
    };
    // A file a member uploads may carry no size in pixels; the image viewer zooms by it.
    if (file.width.is_none() || file.height.is_none())
        && let Ok((w, h)) = image::image_dimensions(&path)
    {
        file.width = Some(w);
        file.height = Some(h);
    }
    Ok((path, file))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_ready_video_plays() {
        assert!(playable(proto::FileStatus::Ready, "video/mp4"));
        assert!(!playable(proto::FileStatus::Ready, "image/png"));
        assert!(!playable(proto::FileStatus::Pending, "video/mp4"));
    }

    #[test]
    fn refusal_codes_map_to_errors() {
        assert_eq!(error_of("not_found"), CardPressError::Gone);
        assert_eq!(error_of("forbidden"), CardPressError::Forbidden);
        assert_eq!(error_of("internal"), CardPressError::Other);
    }

    #[test]
    fn unchanged_card_keeps_its_arc_and_labels_survive_edits() {
        let mut inner = Inner::default();
        let card: Card = serde_json::from_value(serde_json::json!({
            "v": 1, "title": "t", "blocks": [],
            "actions": [{ "id": "ok", "label": "好" }]
        }))
        .unwrap();
        let a = inner.put_card("m", Some("t1"), Some(&card)).unwrap();
        let b = inner.put_card("m", Some("t1"), Some(&card)).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let mut edited = card.clone();
        edited.actions = None;
        let c = inner.put_card("m", Some("t1"), Some(&edited)).unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(inner.labels["m"]["ok"], "好");
        assert!(inner.put_card("m", Some("t1"), None).is_none());
    }

    #[test]
    fn forget_topic_drops_cards_after_missing_message_eviction() {
        let cache = CardCache::default();
        let card: Card = serde_json::from_value(serde_json::json!({
            "v": 1, "title": "t", "blocks": [],
            "actions": [{ "id": "ok", "label": "好" }]
        }))
        .unwrap();
        {
            let mut inner = cache.lock();
            for i in 0..MAX_ENTRIES {
                inner.put_card(&format!("missing-{i}"), None, None);
            }
            // Triggers `bound(&mut inner.cards)` and inserts a topic-owned card.
            inner.put_card("m-live", Some("t-live"), Some(&card));
        }
        cache.forget_topic("t-live", Some(1));
        assert!(
            !cache.lock().cards.contains_key("m-live"),
            "topic card must still be evicted by forget_topic after bound() clears"
        );
    }
}
