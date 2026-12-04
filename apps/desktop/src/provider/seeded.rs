//! A signed-in [`CoreProvider`] on a seeded chat-core cache, with no server: the
//! `topic-core` screenshot scene and the provider tests run the real provider on it.
//!
//! The cache holds one 群 with a 话题 that has a PR link, an answered ask marked `record`,
//! an open review ask for me, a 产出 with two versions (the second one on disk), a done run
//! with its usage, and a second 话题 that cites the 产出. The client is never started, so
//! nothing goes to the network except calls that fail at once on a closed local port.

use std::{path::Path, sync::Arc};

use chat_core::proto::{
    self, CardAnsweredData, Event, EventData, MessageCreatedData, RunUpdatedData, TopicCreatedData,
    TopicLinkedData,
};
use serde_json::json;

use super::{
    CoreProvider, ProviderConfig, open_client,
    session::{self, SavedSession, TokenStorage},
};
use crate::data::ConnectionState;

/// A port nothing listens on: calls fail at once.
const SERVER: &str = "http://127.0.0.1:9";

pub const ME: &str = "01SEEDME000000000000000000";
pub const FORGE: &str = "01SEEDFORGE000000000000000";
/// A bot that has not run this week.
pub const SCOUT: &str = "01SEEDSCOUT000000000000000";
pub const GROUP: &str = "01SEEDGROUP000000000000000";
pub const TOPIC: &str = "01SEEDTOPIC000000000000000";
pub const TOPIC_WEEKLY: &str = "01SEEDWEEKLY00000000000000";
pub const ARTIFACT: &str = "01SEEDART00000000000000000";
pub const RUN: &str = "01SEEDRUN00000000000000000";
/// Forge's run on the weekly report, at work now (实时查看, the desk's running list).
pub const RUN_WEEKLY: &str = "01SEEDRUNWEEKLY00000000000";
pub const RECORD_ASK: &str = "01SEEDASK00000000000000000";
pub const REVIEW_ASK: &str = "01SEEDREVIEW00000000000000";

fn from<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).expect("seed values match the protocol")
}

fn message(id: &str, topic: &str, author: &str, seq: u64, at: u64, body: &str) -> proto::Message {
    from(json!({
        "id": id, "clientMsgId": format!("c-{id}"), "groupId": GROUP, "topicId": topic,
        "authorId": author, "body": body, "mentions": [], "createdSeq": seq, "createdAt": at
    }))
}

fn card(
    id: &str,
    topic: &str,
    seq: u64,
    at: u64,
    fallback: &str,
    card: serde_json::Value,
) -> proto::Message {
    proto::Message {
        kind: Some(proto::MessageKind::Card),
        card_v2: Some(from(card)),
        ..message(id, topic, FORGE, seq, at, fallback)
    }
}

/// The page of version 2 of the 产出.
const REPORT_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>重连测试报告</title></head>
<body><h1>重连测试报告</h1><p>修复后的客户端，每个场景跑 20 次，记录重连耗时和重复消息的条数。</p>
<h2>逐项结果</h2><table><tr><th>场景</th><th>结果</th><th>重复</th></tr>
<tr><td>断网 5 秒</td><td>✓</td><td>0</td></tr><tr><td>断网 60 秒</td><td>✓</td><td>0</td></tr>
<tr><td>合盖休眠 10 分钟</td><td>✓</td><td>0</td></tr><tr><td>切换 Wi-Fi</td><td>✓</td><td>0</td></tr>
<tr><td>服务器重启</td><td>✓</td><td>0</td></tr><tr><td>弱网（丢包 20%）</td><td>✓</td><td>0</td></tr></table>
</body></html>"#;

/// Makes the provider under `root` (emptied first). `now` is the time the 话题 ends at.
/// The diff of the seeded PR, as a run's computer sends it up (`PrDiff` JSON).
pub const PR_DIFF: &str = r#"{"files":[
{"path":"crates/chat-core/src/sync.rs","status":"modified","additions":18,"deletions":6,"patch":"@@ -112,12 +112,24 @@ impl Sync {\n     /// Sends what the server has not acknowledged.\n     pub fn resend(&mut self) {\n-        for m in self.pending.drain(..) {\n-            self.send(m);\n-        }\n+        // Resume after the last seq the server acknowledged; drop what it already has.\n+        let from = self.last_acked;\n+        self.pending.retain(|m| m.seq > from);\n+        for m in &self.pending {\n+            self.send(m.clone());\n+        }\n     }\n \n     pub fn on_ack(&mut self, seq: u64) {\n-        self.last_acked = seq;\n+        self.last_acked = self.last_acked.max(seq);\n+        self.seen.insert(seq);\n     }"},
{"path":"crates/chat-core/src/store/messages.rs","status":"modified","additions":9,"deletions":2,"patch":"@@ -40,7 +40,14 @@ pub fn insert(&self, m: &Message) -> Result<()> {\n-    self.db.execute(INSERT, params![m.id, m.seq, m.body])?;\n+    // A message seen twice after a reconnect is stored once.\n+    self.db.execute(\n+        \"INSERT INTO messages (id, seq, body) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO NOTHING\",\n+        params![m.id, m.seq, m.body],\n+    )?;\n     Ok(())\n }"},
{"path":"crates/chat-core/tests/reconnect.rs","status":"added","additions":46,"deletions":0,"patch":"@@ -0,0 +1,12 @@\n+//! A reconnect in the middle of a send never shows a message twice.\n+\n+#[test]\n+fn a_message_sent_before_a_reconnect_shows_once() {\n+    let mut s = Sync::new();\n+    s.send(msg(1));\n+    s.disconnect();\n+    s.on_ack(1);\n+    s.resend();\n+    assert_eq!(s.pending.len(), 0);\n+}"},
{"path":"docs/sync.md","previousPath":"docs/resend.md","status":"renamed","additions":4,"deletions":1,"patch":"@@ -3,3 +3,6 @@\n-Clients resend every pending message after a reconnect.\n+Clients resend only the messages after the last seq the server acknowledged.\n+The server drops a message id it already stored."},
{"path":"apps/desktop/assets/reconnect.png","status":"added","additions":0,"deletions":0}
],"truncated":true}"#;

pub fn seeded(root: &Path, now: u64) -> Arc<CoreProvider> {
    let _ = std::fs::remove_dir_all(root);
    let provider = CoreProvider::new(ProviderConfig {
        data_root: root.to_path_buf(),
        tokens: TokenStorage::memory(),
        restore: false,
    });
    let me: proto::Member = from(json!({
        "id": ME, "kind": "human", "name": "Joye", "role": "负责人", "level": "owner"
    }));
    let forge: proto::Member = from(json!({
        "id": FORGE, "kind": "bot", "name": "Forge", "role": "工程师", "level": "member"
    }));
    let scout: proto::Member = from(json!({
        "id": SCOUT, "kind": "bot", "name": "Scout", "role": "调研", "level": "member"
    }));
    let group: proto::GroupSummary = from(json!({
        "group": { "id": GROUP, "kind": "group", "name": "开发", "memberIds": [ME, FORGE],
                   "createdBy": ME, "createdAt": now - 86_400_000 },
        "lastSeq": 15, "readSeq": 15, "unread": 0, "mentions": 0
    }));
    let dir = session::account_dir(root, SERVER, ME);
    let client = open_client(SERVER, String::new(), &dir).expect("a cache");
    let store = client.store();
    store
        .apply_welcome(&me, &[me.clone(), forge, scout], &[group])
        .expect("welcome");

    let min = 60_000;
    let t0 = now - 70 * min;
    let topic: proto::Topic = from(json!({
        "id": TOPIC, "groupId": GROUP, "title": "断线重连后消息重复", "status": "waiting_review",
        "createdBy": ME, "createdAt": t0, "rootMessageId": "01SEEDM1", "lastSeq": 11,
        "messageCount": 6, "waitingOn": [ME], "ownerId": FORGE, "lastMessageAt": now - min
    }));
    let weekly: proto::Topic = from(json!({
        "id": TOPIC_WEEKLY, "groupId": GROUP, "title": "本周周报", "status": "open",
        "createdBy": ME, "createdAt": t0, "rootMessageId": "01SEEDW1", "lastSeq": 14,
        "messageCount": 2
    }));
    let artifact = |version: u32, at: u64| -> proto::Artifact {
        from(json!({
            "id": ARTIFACT, "groupId": GROUP, "topicId": TOPIC, "title": "重连测试报告",
            "kind": "html", "currentVersion": version, "createdBy": FORGE,
            "createdAt": t0 + 30 * min, "updatedAt": at
        }))
    };
    let version = |version: u32, at: u64, note: &str| -> proto::ArtifactVersion {
        from(json!({
            "artifactId": ARTIFACT, "version": version, "entry": "index.html",
            "files": [{ "path": "index.html", "fileId": format!("01SEEDFILE{version}"),
                        "size": REPORT_PAGE.len(), "mime": "text/html" }],
            "note": note, "createdBy": FORGE, "createdAt": at, "runId": RUN
        }))
    };
    let run: proto::BotRun = from(json!({
        "id": RUN, "botId": FORGE, "groupId": GROUP, "topicId": TOPIC, "status": "done",
        "requestedBy": ME, "createdAt": t0 + min, "startedAt": t0 + min,
        "endedAt": t0 + 42 * min, "updatedAt": t0 + 42 * min,
        "usage": { "inputTokens": 182_000, "outputTokens": 21_000, "costUsd": 0.86 },
        "durationMs": 41 * min, "resultMessageId": "01SEEDDONE"
    }));
    let weekly_run: proto::BotRun = from(json!({
        "id": RUN_WEEKLY, "botId": FORGE, "groupId": GROUP, "topicId": TOPIC_WEEKLY,
        "status": "running", "requestedBy": ME, "createdAt": now - 9 * min,
        "startedAt": now - 9 * min, "updatedAt": now - min,
        "plan": [
            { "text": "收集本周合并的 PR", "state": "done" },
            { "text": "写周报正文", "state": "current" },
            { "text": "发到话题", "state": "pending" }
        ]
    }));
    let pr = proto::TopicLink::Pr(proto::PrLink {
        merge: None,
        repo: "acme/chat".into(),
        number: 61,
        url: "https://github.com/acme/chat/pull/61".into(),
        title: "按 seq 去重，从最后确认的 seq 续传".into(),
        state: "open".into(),
        checks: ["build", "test", "lint"]
            .iter()
            .map(|n| proto::PrCheck {
                name: (*n).into(),
                conclusion: "success".into(),
            })
            .collect(),
        additions: Some(214),
        deletions: Some(63),
        changed_files: Some(12),
        diff: Some(proto::PrDiffRef {
            file_id: "01SEEDDIFF".into(),
            name: "pr-61.diff.json".into(),
            size: PR_DIFF.len() as u64,
            sha256: pr_diff_sha(),
        }),
    });
    let record_ask = json!({
        "v": 2, "rev": 1, "intent": "ask", "title": "重试间隔怎么改？", "fallback": "重试间隔怎么改？",
        "ask": { "from": [ME], "record": true },
        "blocks": [{ "type": "decision", "id": "choice", "options": [
            { "id": "backoff", "label": "改成指数退避，放进同一个 PR" },
            { "id": "later", "label": "下一个 PR 再改" }
        ] }],
        "actions": [{ "id": "ok", "label": "确定", "style": "primary" }]
    });
    let done = json!({
        "v": 2, "rev": 1, "intent": "done", "title": "修好了断线重连后的重复消息",
        "fallback": "修好了断线重连后的重复消息", "data": { "runId": RUN },
        "blocks": [
            { "type": "text", "id": "result", "text": "修好了断线重连后的重复消息" },
            { "type": "evidence", "id": "tests", "label": "测试：148 个通过", "state": "pass" },
            { "type": "ref", "id": "pr-1", "label": "acme/chat#61",
              "target": { "kind": "pr", "url": "https://github.com/acme/chat/pull/61",
                          "repo": "acme/chat", "number": 61 } },
            { "type": "ref", "id": "artifact-1", "label": "重连测试报告（第 2 版）",
              "target": { "kind": "artifact", "artifactId": ARTIFACT, "version": 2 } }
        ]
    });
    let review = json!({
        "v": 2, "rev": 1, "intent": "ask", "title": "审 PR #61：按 seq 去重", "fallback": "请审 PR #61",
        "ask": { "from": [ME] },
        "blocks": [
            { "type": "text", "id": "why", "text": "12 个文件，测试都过了。" },
            { "type": "ref", "id": "pr", "label": "acme/chat#61",
              "target": { "kind": "pr", "url": "https://github.com/acme/chat/pull/61",
                          "repo": "acme/chat", "number": 61 } }
        ],
        "actions": [
            { "id": "approve", "label": "批准合并", "style": "primary" },
            { "id": "changes", "label": "要求修改" }
        ]
    });
    let cite = json!({
        "v": 2, "rev": 1, "intent": "info", "title": "本周周报", "fallback": "本周周报",
        "blocks": [{ "type": "ref", "id": "r", "label": "重连测试报告",
                     "target": { "kind": "artifact", "artifactId": ARTIFACT, "version": 2 } }]
    });
    let ev = |seq: u64, actor: &str, at: u64, data: EventData| Event {
        seq,
        group_id: GROUP.into(),
        at,
        actor_id: actor.into(),
        data,
    };
    let created = |m: proto::Message| {
        let (seq, at, actor) = (m.created_seq, m.created_at, m.author_id.clone());
        ev(
            seq,
            &actor,
            at,
            EventData::MessageCreated(Box::new(MessageCreatedData { message: m })),
        )
    };
    let events = vec![
        ev(
            1,
            ME,
            t0,
            EventData::TopicCreated(TopicCreatedData { topic }),
        ),
        created(message(
            "01SEEDM1",
            TOPIC,
            ME,
            2,
            t0,
            "断线重连以后，同一条消息会出现两次。",
        )),
        created(message(
            "01SEEDM2",
            TOPIC,
            FORGE,
            3,
            t0 + 2 * min,
            "找到了：重连后从头拉了一遍。改成按 seq 去重，从最后确认的 seq 续传。",
        )),
        created(card(
            RECORD_ASK,
            TOPIC,
            4,
            t0 + 10 * min,
            "重试间隔怎么改？",
            record_ask,
        )),
        ev(
            5,
            ME,
            t0 + 12 * min,
            EventData::CardAnswered(CardAnsweredData {
                message_id: RECORD_ASK.into(),
                rev: 1,
                action_id: "ok".into(),
                inputs: Some([("choice".to_string(), json!("backoff"))].into()),
                edited_values: None,
                ..Default::default()
            }),
        ),
        ev(
            6,
            FORGE,
            t0 + 30 * min,
            EventData::ArtifactCreated(proto::ArtifactVersionResponse {
                artifact: artifact(1, t0 + 30 * min),
                version: version(1, t0 + 30 * min, "第一版"),
            }),
        ),
        ev(
            7,
            FORGE,
            t0 + 40 * min,
            EventData::ArtifactVersionAdded(proto::ArtifactVersionResponse {
                artifact: artifact(2, t0 + 40 * min),
                version: version(2, t0 + 40 * min, "补了弱网场景"),
            }),
        ),
        ev(
            8,
            FORGE,
            t0 + 41 * min,
            EventData::TopicLinked(TopicLinkedData {
                topic_id: TOPIC.into(),
                link: pr,
            }),
        ),
        created(card(
            "01SEEDDONE",
            TOPIC,
            9,
            t0 + 42 * min,
            "修好了断线重连后的重复消息",
            done,
        )),
        ev(
            10,
            FORGE,
            t0 + 42 * min,
            EventData::RunUpdated(RunUpdatedData { run }),
        ),
        created(card(
            REVIEW_ASK,
            TOPIC,
            11,
            now - min,
            "请审 PR #61",
            review,
        )),
        ev(
            12,
            ME,
            t0,
            EventData::TopicCreated(TopicCreatedData { topic: weekly }),
        ),
        created(message(
            "01SEEDW1",
            TOPIC_WEEKLY,
            ME,
            13,
            t0,
            "这周的周报。",
        )),
        created(card(
            "01SEEDW2",
            TOPIC_WEEKLY,
            14,
            t0 + 50 * min,
            "本周周报",
            cite,
        )),
        ev(
            15,
            FORGE,
            now - min,
            EventData::RunUpdated(RunUpdatedData { run: weekly_run }),
        ),
    ];
    store.apply_events(GROUP, &events).expect("events");
    // The seed is each 话题's whole history: nothing older is on a server, so the
    // thread opens with its start block, not with a page that never arrives.
    for topic in [TOPIC, TOPIC_WEEKLY] {
        store.insert_history(topic, &[], false).expect("history");
    }

    // Version 2 is on disk, as after it was opened once.
    if let Ok(dir) =
        chat_core::artifacts::version_dir(&client.config().artifacts_dir(), ARTIFACT, 2)
    {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("index.html"), REPORT_PAGE);
        let mut marker = dir.as_os_str().to_owned();
        marker.push(".complete");
        let _ = std::fs::write(std::path::PathBuf::from(marker), b"");
    }

    // The PR's diff is in the file cache, as after the 改动 pane read it once.
    let files = client.config().files_dir().join(pr_diff_sha());
    if std::fs::create_dir_all(&files).is_ok() {
        let path = files.join("pr-61.diff.json");
        if std::fs::write(&path, PR_DIFF).is_ok() {
            let _ = store.file_cache_put(
                &pr_diff_sha(),
                &path.to_string_lossy(),
                PR_DIFF.len() as u64,
            );
        }
    }

    provider.install(SavedSession::new(SERVER, me), client, dir);
    provider.state().connection = Some(ConnectionState::Online);
    provider
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{
        ChatProvider as _,
        v2::{AskKind, ChangeState},
    };

    #[test]
    fn the_real_provider_reads_the_v2_topic_parts_from_the_cache() {
        let root = std::env::temp_dir().join(format!("seeded-provider-{}", std::process::id()));
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let p = seeded(&root, now);

        let ch = p
            .topic_changes(GROUP, TOPIC)
            .expect("改动 from the PR link");
        assert_eq!(
            (ch.number, ch.additions, ch.deletions, ch.files),
            (61, 214, 63, 12)
        );
        assert_eq!((ch.checks_passed, ch.checks_total), (3, 3));
        assert_eq!(ch.state, ChangeState::Open);

        let decisions = p.topic_decisions(GROUP, TOPIC);
        assert_eq!(decisions.len(), 1);
        assert!(decisions[0].text.contains("改成指数退避，放进同一个 PR"));
        assert_eq!(decisions[0].by, ME);

        let usage = p.run_usage(RUN).expect("usage");
        assert_eq!(usage.duration_ms, 41 * 60_000);
        assert_eq!(usage.input_tokens, Some(182_000));

        let story = p.artifact_story(ARTIFACT).expect("来龙去脉");
        assert_eq!(story.topic, Some((GROUP.into(), TOPIC.into())));
        assert_eq!(story.made_by.as_deref(), Some(FORGE));
        assert_eq!(story.asked_by.as_deref(), Some(ME));
        assert_eq!(
            story.version_notes,
            [(2, "补了弱网场景".to_string()), (1, "第一版".to_string())]
        );
        assert_eq!(story.decisions.len(), 1);
        assert_eq!(
            story.cited_by,
            [(GROUP.into(), TOPIC_WEEKLY.into(), "本周周报".into())]
        );

        let preview = p.artifact_preview(ARTIFACT, 2).expect("a preview of v2");
        assert_eq!(preview.title, "重连测试报告");
        assert_eq!(preview.rows.len(), 6);
        assert!(preview.rows.iter().all(|r| r.ok == Some(true)));
        assert_eq!(p.artifact_thumb(ARTIFACT).map(|t| t.rows.len()), Some(4));

        // The pinned card is the review ask; 批准合并 answers it and the change merges.
        let ask = p.pinned_ask(GROUP, TOPIC).expect("an ask for me");
        assert_eq!(
            (ask.kind, ask.message_id.as_deref()),
            (AskKind::Review, Some(REVIEW_ASK))
        );
        assert_eq!(p.changes_approval(GROUP, TOPIC), None);
        drop(p.approve_changes(GROUP, TOPIC));
        let pending = p.card_v2_pending(GROUP, REVIEW_ASK).expect("my answer");
        assert_eq!(pending.action_id, "approve");
        let (by, _) = p.changes_approval(GROUP, TOPIC).expect("approved");
        assert_eq!(by, ME);
        assert_eq!(
            p.topic_changes(GROUP, TOPIC).map(|c| c.state),
            Some(ChangeState::Merging)
        );

        // Without a review card there is nothing to approve.
        assert_eq!(p.changes_approval(GROUP, TOPIC_WEEKLY), None);
        p.sign_out_local_for_selftest();
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn an_anonymous_run_names_no_requester() {
        let root = std::env::temp_dir().join(format!("seeded-anon-{}", std::process::id()));
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let p = seeded(&root, now);
        assert_eq!(
            p.runs(GROUP, TOPIC)
                .iter()
                .find(|r| r.id == RUN)
                .and_then(|r| r.requested_by.clone())
                .as_deref(),
            Some(ME)
        );

        // An answer to a private card started the run: the server names nobody.
        let run: proto::BotRun = from(json!({
            "id": RUN, "botId": FORGE, "groupId": GROUP, "topicId": TOPIC, "status": "done",
            "requestedBy": "anonymous", "createdAt": now - 60_000, "updatedAt": now
        }));
        let event = Event {
            seq: 16,
            group_id: GROUP.into(),
            at: now,
            actor_id: FORGE.into(),
            data: EventData::RunUpdated(RunUpdatedData { run }),
        };
        let a = p.account().expect("signed in");
        a.client
            .store()
            .apply_events(GROUP, &[event])
            .expect("event");
        let runs = p.runs(GROUP, TOPIC);
        let r = runs.iter().find(|r| r.id == RUN).expect("the run");
        assert_eq!(r.requested_by, None);
        let story = p.artifact_story(ARTIFACT).expect("来龙去脉");
        assert_eq!(story.asked_by, None);
        p.sign_out_local_for_selftest();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_caches_stay_in_sync_with_direct_store_writes() {
        let root = std::env::temp_dir().join(format!("seeded-read-cache-{}", std::process::id()));
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let p = seeded(&root, now);

        // Prime all read-through caches.
        let members_before = p.members();
        let groups_before = p.groups();
        let decisions_before = p.topic_decisions(GROUP, TOPIC);
        let proof_before = p.message_proof(GROUP, "01SEEDDONE");
        let artifacts_before = p.artifacts(GROUP, TOPIC);
        let side_chats_before = p.side_chat_topics();
        assert_eq!(members_before, p.members());
        assert_eq!(groups_before, p.groups());
        assert_eq!(decisions_before, p.topic_decisions(GROUP, TOPIC));
        assert_eq!(proof_before, p.message_proof(GROUP, "01SEEDDONE"));
        assert_eq!(artifacts_before, p.artifacts(GROUP, TOPIC));
        assert_eq!(side_chats_before, p.side_chat_topics());
        assert!(!proof_before.is_empty());
        assert!(!artifacts_before.is_empty());

        // Direct store write without `emit`: `Store::revision()` invalidates caches immediately.
        let updated_me: proto::Member = from(json!({
            "id": ME, "kind": "human", "name": "Joye Renamed", "role": "架构", "level": "owner"
        }));
        let a = p.account().expect("signed in");
        a.client
            .store()
            .apply_directory(Some(std::slice::from_ref(&updated_me)), None, None)
            .expect("directory");

        assert_eq!(p.member(ME).unwrap().name, "Joye Renamed");
        match p.session() {
            crate::data::SessionState::SignedIn { me, .. } => {
                assert_eq!(me.name, "Joye Renamed");
                assert_eq!(me.role.as_deref(), Some("架构"));
            }
            other => panic!("expected signed in, got {other:?}"),
        }

        // Direct group rename event updates cached `groups()` immediately.
        let rename = Event {
            seq: 16,
            group_id: GROUP.into(),
            at: now,
            actor_id: ME.into(),
            data: EventData::GroupUpdated(proto::GroupUpdatedData {
                name: "核心研发".into(),
                purpose: Some("性能优化".into()),
            }),
        };
        a.client
            .store()
            .apply_events(GROUP, &[rename])
            .expect("rename");
        assert_eq!(p.groups()[0].name, "核心研发");

        // `topics()` and `topic()` caches hit and invalidate immediately on direct TopicUpdated.
        let topics_before = p.topics(GROUP);
        let single_before = p.topic(GROUP, TOPIC).expect("topic exists");
        assert_eq!(topics_before, p.topics(GROUP));
        assert_eq!(Some(single_before.clone()), p.topic(GROUP, TOPIC));

        let retitled = Event {
            seq: 17,
            group_id: GROUP.into(),
            at: now + 10,
            actor_id: ME.into(),
            data: EventData::TopicUpdated(proto::TopicUpdatedData {
                topic_id: TOPIC.into(),
                title: Some("重连去重与缓存一致性".into()),
                ..Default::default()
            }),
        };
        a.client
            .store()
            .apply_events(GROUP, &[retitled])
            .expect("topic update");
        assert_eq!(p.topic(GROUP, TOPIC).unwrap().title, "重连去重与缓存一致性");
        assert!(
            p.topics(GROUP)
                .iter()
                .any(|t| t.id == TOPIC && t.title == "重连去重与缓存一致性")
        );

        // `all_newest_run_statuses`, `topic_bot_signals`, and `latest_message_at_or_before`.
        let newest_runs = p.all_newest_run_statuses();
        let expected_run = p
            .runs(GROUP, TOPIC)
            .into_iter()
            .find(|r| r.bot_id == FORGE)
            .map(|r| r.status);
        assert_eq!(
            newest_runs
                .get(&(GROUP.to_string(), TOPIC.to_string()))
                .and_then(|m| m.get(FORGE))
                .copied(),
            expected_run
        );
        let mut v1_ask = message("01V1ASK", TOPIC, SCOUT, 18, now + 20, "请确认");
        v1_ask.streaming = Some(true);
        v1_ask.card = Some(from(json!({
            "v": 1,
            "tone": "warning",
            "title": "请确认",
            "blocks": [],
            "actions": [{ "id": "ok", "label": "好" }]
        })));
        a.client
            .store()
            .apply_events(
                GROUP,
                &[Event {
                    seq: 18,
                    group_id: GROUP.into(),
                    at: now + 20,
                    actor_id: SCOUT.into(),
                    data: EventData::MessageCreated(Box::new(MessageCreatedData {
                        message: v1_ask,
                    })),
                }],
            )
            .expect("v1 ask");
        let (streaming, asking) = p.topic_bot_signals(GROUP, TOPIC, 30, 4);
        assert!(streaming.contains(SCOUT));
        assert!(asking.contains(SCOUT));
        // Second call hits the `(generation, store.revision())` cache identically.
        assert_eq!(
            p.topic_bot_signals(GROUP, TOPIC, 30, 4),
            (streaming, asking)
        );
        // Prime `CardCache` for `01V1ASK`, then edit the v1 card in place to have no actions:
        // `topic_bot_signals` must drop `SCOUT` from `asking` instead of trusting stale `CardCache`.
        assert!(p.card(GROUP, "01V1ASK").is_some());
        let resolved_card: proto::Card = from(json!({
            "v": 1,
            "tone": "neutral",
            "title": "已确认",
            "blocks": [],
            "actions": []
        }));
        a.client
            .store()
            .apply_events(
                GROUP,
                &[Event {
                    seq: 19,
                    group_id: GROUP.into(),
                    at: now + 30,
                    actor_id: SCOUT.into(),
                    data: EventData::MessageUpdated(proto::MessageUpdatedData {
                        message_id: "01V1ASK".into(),
                        body: "已确认".into(),
                        edited_at: now + 30,
                        streaming: false,
                        card: Some(resolved_card),
                        ..Default::default()
                    }),
                }],
            )
            .expect("resolve v1 ask");
        let (streaming_after, asking_after) = p.topic_bot_signals(GROUP, TOPIC, 30, 4);
        assert!(
            !streaming_after.contains(SCOUT),
            "streaming cleared after MessageUpdated"
        );
        assert!(
            !asking_after.contains(SCOUT),
            "in-place v1 card edit must invalidate CardCache and clear waiting ask"
        );
        assert_eq!(p.card(GROUP, "01V1ASK").unwrap().title, "已确认");

        // `artifact(id)` and `quoted_message(...)` caches hit and invalidate on store writes.
        let art_before = p.artifact(ARTIFACT).expect("artifact exists");
        assert_eq!(Some(art_before.clone()), p.artifact(ARTIFACT));
        let quote_before = p
            .quoted_message(GROUP, TOPIC, "01SEEDM1")
            .expect("quoted message exists");
        assert_eq!(
            Some(quote_before),
            p.quoted_message(GROUP, TOPIC, "01SEEDM1")
        );
        a.client
            .store()
            .apply_events(
                GROUP,
                &[Event {
                    seq: 20,
                    group_id: GROUP.into(),
                    at: now + 35,
                    actor_id: ME.into(),
                    data: EventData::MessageUpdated(proto::MessageUpdatedData {
                        message_id: "01SEEDM1".into(),
                        body: "断线重连以后，同一条消息会出现两次（已复现）。".into(),
                        edited_at: now + 35,
                        ..Default::default()
                    }),
                }],
            )
            .expect("edit quoted message");
        assert_eq!(
            p.quoted_message(GROUP, TOPIC, "01SEEDM1").unwrap().body,
            "断线重连以后，同一条消息会出现两次（已复现）。"
        );

        let win = p.messages(GROUP, TOPIC, 200);
        let expected_max = win
            .messages
            .iter()
            .filter(|m| m.created_seq > 0)
            .map(|m| m.created_at)
            .max();
        assert_eq!(
            p.latest_message_at_or_before(GROUP, TOPIC, None),
            expected_max
        );

        // Pending/outbox `message_block_refs` caches empty lookups and invalidates on outbox push.
        let mut pending_msg = win.messages[0].clone();
        pending_msg.id = String::new();
        pending_msg.client_msg_id = "01PENDINGREF".into();
        pending_msg.created_seq = 0;
        pending_msg.send_state = crate::data::SendState::Pending;
        assert!(p.message_block_refs(&pending_msg).is_empty());
        assert!(p.message_block_refs(&pending_msg).is_empty());
        let op: chat_core::store::OutboxOp = from(json!({
            "kind": "send",
            "group_id": GROUP,
            "topic_id": TOPIC,
            "title": null,
            "body": "> ref\nhi",
            "mentions": [],
            "block_refs": [{
                "messageId": "01SEEDDONE",
                "blockId": "md:0",
                "label": "重连去重"
            }]
        }));
        a.client
            .store()
            .outbox_push(&chat_core::store::OutboxItem {
                id: "01PENDINGREF".into(),
                op,
                attempts: 0,
                last_error: None,
                state: chat_core::store::OutboxState::Pending,
                created_at: now,
            })
            .expect("outbox push");
        let pending_refs = p.message_block_refs(&pending_msg);
        assert_eq!(pending_refs.len(), 1);
        assert_eq!(pending_refs[0].source.label, "重连去重");

        // In-flight file-upload messages (`files.jobs`, before outbox enqueue) also expose `block_refs`.
        let sample_file = root.join("upload-ref.txt");
        std::fs::write(&sample_file, b"sample").expect("sample upload file");
        let draft_key = crate::data::DraftKey::topic(GROUP, TOPIC);
        p.attach_files(&draft_key, vec![crate::data::NewFile::Path(sample_file)]);
        let mut file_ids = Vec::new();
        for _ in 0..200 {
            file_ids = p
                .draft(&draft_key)
                .files
                .into_iter()
                .map(|f| f.id)
                .collect();
            if !file_ids.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(file_ids.len(), 1);
        let ref_input: proto::BlockRefInput = from(json!({
            "messageId": "01SEEDDONE",
            "blockId": "md:0",
            "label": "附件引用"
        }));
        p.send_with_refs(
            crate::data::SendRequest {
                group_id: GROUP.into(),
                topic_id: TOPIC.into(),
                body: "带附件的引用回复".into(),
                mentions: Vec::new(),
                quote_of: None,
            },
            &draft_key,
            file_ids,
            vec![ref_input],
        );
        let win_with_upload = p.messages(GROUP, TOPIC, 200);
        let upload_msg = win_with_upload
            .messages
            .iter()
            .find(|m| m.body.contains("带附件的引用回复"))
            .expect("upload job message visible in timeline");
        let upload_refs = p.message_block_refs(upload_msg);
        assert_eq!(upload_refs.len(), 1);
        assert_eq!(upload_refs[0].source.label, "附件引用");

        // `topic_bot_signals` reads `card_actions` directly from SQLite at the current store
        // revision so an async `CardCache::presses` invalidation lag never leaves a bot stuck
        // in `NeedsInput`.
        let ask_card: proto::Card = from(json!({
            "v": 1,
            "tone": "warning",
            "title": "需要确认",
            "blocks": [],
            "actions": [{ "id": "approve", "label": "确认" }]
        }));
        let mut ask_msg = message("01SEEDV1ASK", TOPIC, FORGE, 21, now + 1000, "请确认");
        ask_msg.card = Some(ask_card);
        a.client
            .store()
            .apply_events(
                GROUP,
                &[Event {
                    seq: 21,
                    group_id: GROUP.into(),
                    at: now + 1000,
                    actor_id: FORGE.into(),
                    data: EventData::MessageCreated(Box::new(MessageCreatedData {
                        message: ask_msg,
                    })),
                }],
            )
            .expect("v1 ask card event");
        // Prime `CardCache::presses` with an empty presses list BEFORE `CardActioned`.
        assert!(p.card_presses(GROUP, "01SEEDV1ASK").is_empty());
        let (_, asks_before) = p.topic_bot_signals(GROUP, TOPIC, 10, 10);
        assert!(asks_before.contains(FORGE));
        // Apply `CardActioned` directly to SQLite without calling `cards.on_actioned()`.
        a.client
            .store()
            .apply_events(
                GROUP,
                &[Event {
                    seq: 22,
                    group_id: GROUP.into(),
                    at: now + 2000,
                    actor_id: ME.into(),
                    data: EventData::CardActioned(proto::CardActionedData {
                        message_id: "01SEEDV1ASK".into(),
                        action_id: "approve".into(),
                        value: None,
                    }),
                }],
            )
            .expect("card actioned event");
        let (_, asks_after) = p.topic_bot_signals(GROUP, TOPIC, 10, 10);
        assert!(
            !asks_after.contains(FORGE),
            "topic_bot_signals must clear NeedsInput even before CardCache::on_actioned runs"
        );

        p.sign_out_local_for_selftest();
        assert!(p.groups().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}

// desktop-data: the page aggregates on the seeded cache (成员, 首页, 群, 产出).
#[cfg(test)]
mod data_tests;

fn pr_diff_sha() -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(PR_DIFF.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
