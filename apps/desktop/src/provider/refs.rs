//! 引用提问 for [`super::CoreProvider`] (the inc-refs track owns this file): the references of
//! messages the timeline shows, the chips of drafts, and sends with `blockRefs`.
//!
//! Rows read references on every frame, so they come from memory: [`RefsCache::remember`]
//! keeps them from the messages the timeline reads; a queued send of mine reads them from
//! its outbox row.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use chat_core::{
    OutboxItem, OutboxOp,
    proto::{self, BlockRef, BlockRefInput},
};

use super::{CoreProvider, convert::pending_cid};
use crate::data::{
    AddRef, Change, ClientMsgId, DraftKey, DraftRef, Message, PendingFileId, SendRequest,
};

const MAX_ENTRIES: usize = 5000;

type PendingKey = (u64, u64, u64);
type PendingRefsMap = HashMap<String, Arc<[BlockRef]>>;

#[derive(Default)]
pub struct RefsCache {
    inner: Mutex<HashMap<String, Arc<[BlockRef]>>>,
    pending: Mutex<(PendingKey, PendingRefsMap)>,
}

fn empty_refs() -> Arc<[BlockRef]> {
    static EMPTY: std::sync::OnceLock<Arc<[BlockRef]>> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::from([])).clone()
}

fn arc_refs(v: Vec<BlockRef>) -> Arc<[BlockRef]> {
    if v.is_empty() {
        empty_refs()
    } else {
        Arc::from(v)
    }
}

impl RefsCache {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<[BlockRef]>>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_pending(&self) -> MutexGuard<'_, (PendingKey, PendingRefsMap)> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keeps the references of the messages the timeline read (also an empty list, so a
    /// message without references never reads the store again).
    pub fn remember(&self, messages: &[proto::Message]) {
        let mut map = self.lock();
        if map.len() >= MAX_ENTRIES {
            map.clear();
        }
        for m in messages.iter().filter(|m| !m.id.is_empty()) {
            let entry = match &m.block_refs {
                Some(r) if !r.is_empty() => Arc::from(r.as_slice()),
                _ => empty_refs(),
            };
            map.insert(m.id.clone(), entry);
        }
    }

    /// Keeps the references of outbox sends already read for a topic window.
    pub fn remember_pending(&self, key: PendingKey, topic_id: &str, items: &[OutboxItem]) {
        let mut guard = self.lock_pending();
        if guard.0 != key || guard.1.len() >= MAX_ENTRIES {
            guard.0 = key;
            guard.1.clear();
        }
        for item in items {
            let entry = match &item.op {
                OutboxOp::Send {
                    block_refs: Some(r),
                    ..
                } if !r.is_empty() => arc_refs(queued_refs(r, topic_id)),
                _ => empty_refs(),
            };
            guard.1.insert(item.id.clone(), entry);
        }
    }
}

/// The references a queued send carries, as the server will store them (the source topic is
/// the message's own until the ack fills it).
fn queued_refs(refs: &[BlockRefInput], topic_id: &str) -> Vec<BlockRef> {
    refs.iter()
        .map(|r| BlockRef {
            source: r.clone(),
            source_author_id: None,
            source_topic_id: topic_id.to_string(),
            deleted: None,
        })
        .collect()
}

impl CoreProvider {
    pub(super) fn refs_supported_inner(&self) -> bool {
        self.account()
            .is_some_and(|a| a.client.server_has("refs/1"))
    }

    pub(super) fn add_draft_ref_inner(&self, key: &DraftKey, r: DraftRef) -> AddRef {
        let added = self.shared.drafts.add_ref(key, r);
        if added == AddRef::Added {
            self.draft_changed(key, true);
        }
        added
    }

    pub(super) fn remove_draft_ref_inner(&self, key: &DraftKey, index: usize) {
        if self.shared.drafts.remove_ref(key, index) {
            self.draft_changed(key, true);
        }
    }

    pub(super) fn message_block_refs_inner(&self, message: &Message) -> Vec<BlockRef> {
        if !message.id.is_empty() {
            if let Some(r) = self.shared.refs.lock().get(&message.id) {
                return if r.is_empty() { Vec::new() } else { r.to_vec() };
            }
            let Some(a) = self.account() else {
                return Vec::new();
            };
            let refs = a
                .client
                .store()
                .message(&message.id)
                .ok()
                .flatten()
                .and_then(|m| m.block_refs)
                .unwrap_or_default();
            let entry = arc_refs(refs);
            let mut map = self.shared.refs.lock();
            if map.len() >= MAX_ENTRIES {
                map.clear();
            }
            let out = if entry.is_empty() {
                Vec::new()
            } else {
                entry.to_vec()
            };
            map.insert(message.id.clone(), entry);
            return out;
        }
        // My message on its way: the outbox row (or an in-flight upload job) holds what goes out.
        let Some(a) = self.account() else {
            return Vec::new();
        };
        let pkey = (
            self.state().generation,
            a.client.store().revision(),
            self.shared.files.jobs_stamp(),
        );
        {
            let guard = self.shared.refs.lock_pending();
            if guard.0 == pkey
                && let Some(r) = guard.1.get(&message.client_msg_id)
            {
                return if r.is_empty() { Vec::new() } else { r.to_vec() };
            }
        }
        let refs = match a.client.store().outbox_get(&message.client_msg_id) {
            Ok(Some(item)) => match &item.op {
                OutboxOp::Send {
                    block_refs: Some(r),
                    ..
                } => queued_refs(r, &message.topic_id),
                _ => Vec::new(),
            },
            _ => self
                .job_block_refs(&message.client_msg_id)
                .map(|r| queued_refs(&r, &message.topic_id))
                .unwrap_or_default(),
        };
        let entry = arc_refs(refs);
        let out = if entry.is_empty() {
            Vec::new()
        } else {
            entry.to_vec()
        };
        let mut guard = self.shared.refs.lock_pending();
        if guard.0 != pkey || guard.1.len() >= MAX_ENTRIES {
            guard.0 = pkey;
            guard.1.clear();
        }
        guard.1.insert(message.client_msg_id.clone(), entry);
        out
    }

    /// A send with references. With files, the upload job carries them to its send.
    pub(super) fn send_with_refs_inner(
        &self,
        request: SendRequest,
        key: &DraftKey,
        files: Vec<PendingFileId>,
        refs: Vec<BlockRefInput>,
    ) -> ClientMsgId {
        use crate::data::ChatProvider as _;
        if refs.is_empty() {
            return self.send_with_files(request, key, files);
        }
        if !files.is_empty() {
            let job = self.start_upload_job(
                key,
                &files,
                Some(request.topic_id.clone()),
                None,
                request.body.clone(),
                request.mentions.clone(),
                request.quote_of.clone(),
                Some(refs.clone()),
            );
            if let Some(id) = job {
                return id;
            }
        }
        let Some(a) = self.account() else {
            return String::new();
        };
        let real = self.resolve_topic(&request.topic_id);
        let req = chat_core::SendRequest {
            group_id: request.group_id.clone(),
            topic_id: Some(real.clone()),
            body: request.body.clone(),
            mentions: request.mentions.clone(),
            reply_to: request.quote_of.clone(),
            block_refs: Some(refs),
            ..Default::default()
        };
        let result = match pending_cid(&real) {
            // The topic has no server id yet: queue the follow-up behind its first message.
            Some(root) => a.client.send_after(
                root,
                chat_core::SendRequest {
                    topic_id: None,
                    ..req
                },
            ),
            None => a.client.send(req),
        };
        match result {
            Ok(cid) => {
                self.emit(vec![Change::Messages {
                    group_id: request.group_id,
                    topic_id: request.topic_id,
                }]);
                cid
            }
            Err(e) => {
                tracing::warn!(error = %e, "send with references refused");
                String::new()
            }
        }
    }
}
