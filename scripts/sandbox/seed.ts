#!/usr/bin/env bun
// Fills a fresh server with the sample team, through the public API only (the bot SDK and the
// HTTP routes of docs/protocol.md): the same path the real app and real bots use. The local
// sandbox (scripts/sandbox/up.ts) runs it once; CI runs it against `wrangler dev` so a wire
// change that breaks it fails the PR.
//
// The team: Joye (所有者), four interns (陈晨 is a 管理员), eight AI members with their characters, the 群 开发 /
// 运维 / 夹夹增长 / 全员, 话题 in every state (working with a plan, waiting on me for an
// approval, a choice or a draft, waiting on someone else, done with proof), 产出, decisions,
// reactions and two 私聊. Add a sample here when you add a screen that needs one.
//
// Usage: bun scripts/sandbox/seed.ts --url http://127.0.0.1:8850 --admin-secret-file <file> --out <dir>
// Writes <dir>/owner-token, admin-token (陈晨), member-token (小王) and newcomer-token (小林,
// new and on no 话题) (mode 600) and
// <dir>/seed.json (ids, no secrets). Prints no secret.
import { chmodSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  approvalCard,
  blocks,
  Bot,
  composeCard,
  decisionCard,
  draftCard,
  formCard,
  type Target,
} from "../../packages/bot-sdk/src/index.ts";
import { mainTopicId } from "../../packages/protocol/src/topic.ts";
import { picture } from "./pictures.ts";

type Json = Record<string, unknown>;

export interface SeedOptions {
  url: string;
  adminSecret: string;
  out: string;
  log?: (line: string) => void;
  /**
   * Starts the sample machine (machine.ts) with `<out>/machine-token` and resolves once it is
   * connected; then a few runs go to it. Without it (CI) the machine is made but runs nothing.
   */
  startMachine?: () => Promise<void>;
}

/** The sample owner's sign-in email. */
export const OWNER_EMAIL = "owner@example.com";
/** The sample owner's password (sandbox only), for 邮箱和密码 sign-in. */
export const OWNER_PASSWORD = "sandbox-password";

/** AI members that run on the sample machine, and their runtime. */
const RUNNERS = [
  ["forge", "claude"],
  ["scout", "claude"],
  ["ledger", "claude"],
  ["taro", "codex"],
] as const;

/**
 * The sample machine for the owner's monitor (机器监控): a machine named runner-1 whose token
 * goes to `<out>/machine-token` (mode 600), and Forge, Scout, Ledger and Taro pinned to it. With
 * `startMachine`, people then hand each of them work, so the machine has runs to show. Returns
 * the machine id.
 */
export async function seedMachine(o: SeedOptions, owner: string, ids: Record<string, string>, groups: { dev: string; growth: string }): Promise<string> {
  const log = o.log ?? ((l: string) => console.log(l));
  const url = o.url.replace(/\/+$/, "");
  const m = await call<{ machine: { id: string }; token: string }>(url, "POST", "/v1/machines", {
    token: owner,
    body: { name: "runner-1", labels: ["sandbox"], note: "沙盒主机，用来跑开发、测试和日常巡检" },
  });
  writeSecret(join(o.out, "machine-token"), m.token);
  for (const [k, runtime] of RUNNERS) {
    const placement = k === "taro" ? { machineIds: [m.machine.id] } : { machineId: m.machine.id };
    await call(url, "PUT", `/v1/bots/${ids[k]}/runner`, { token: owner, body: { runtime, labels: [], ...placement } });
  }
  log("machine: runner-1");
  if (!o.startMachine) return m.machine.id;
  await o.startMachine();
  const me = new Bot({ url, token: owner, client: { name: "sandbox-seed", version: "1" }, logLevel: "warn", markRead: false });
  await me.start();
  try {
    const work: [string, string, string][] = [
      [groups.dev, "forge", "@Forge 把登录页的端到端测试补齐"],
      [groups.dev, "forge", "@Forge 看看为什么夜间构建变慢了"],
      [groups.dev, "scout", "@Scout 验收一下 v2.15 的搜索高亮"],
      [groups.dev, "scout", "@Scout 回归一遍断线重连"],
      [groups.growth, "ledger", "@Ledger 对一下十月的账单"],
      [groups.growth, "taro", "@Taro 把这周的微博排期发出来"],
    ];
    for (const [groupId, k, body] of work) {
      await me.startTopic(groupId, { title: body.replace(/^@\S+ /, ""), body, mentions: [ids[k]] });
    }
  } finally {
    await me.stop();
  }
  log("runs: 6 on runner-1");
  return m.machine.id;
}

/**
 * Weekly budgets in cents. Scout's two sample runs run straight through (machine.ts asks for
 * approval on every third Claude run and fails 8% at random), and one costs $0.36-2.70, so its
 * $0.40 is passed once either ends; Forge and Tata stay well under theirs.
 */
const BUDGETS = [
  ["scout", 40],
  ["forge", 2000],
  ["tata", 5000],
] as const;

const HUMANS = [
  { key: "xiaowang", name: "小王", role: "前端实习" },
  { key: "lixue", name: "李雪", role: "运营实习" },
  { key: "alex", name: "Alex Chen", role: "后端实习" },
  { key: "chenchen", name: "陈晨", role: "设计实习" },
] as const;

const BOTS = [
  { key: "jojo", name: "Jojo", role: "主助手", character: "jojo" },
  { key: "tata", name: "Tata", role: "产品负责人", character: "o03" },
  { key: "pocket", name: "Pocket", role: "幕僚长", character: "o05" },
  { key: "forge", name: "Forge", role: "开发", character: "o08" },
  { key: "watch", name: "Watch", role: "运维", character: "o11" },
  { key: "scout", name: "Scout", role: "测试验收", character: "o07" },
  { key: "ledger", name: "Ledger", role: "数据", character: "h02" },
  { key: "taro", name: "Taro", role: "社媒发布", character: "h03" },
] as const;

type Key = "joye" | (typeof HUMANS)[number]["key"] | (typeof BOTS)[number]["key"];

async function call<T>(url: string, method: string, path: string, opts: { token?: string; admin?: string; body?: unknown } = {}): Promise<T> {
  const headers: Record<string, string> = { "content-type": "application/json" };
  if (opts.token) headers.authorization = `Bearer ${opts.token}`;
  if (opts.admin) headers["x-admin-secret"] = opts.admin;
  const res = await fetch(`${url}${path}`, {
    method,
    headers,
    body: opts.body === undefined ? undefined : JSON.stringify(opts.body),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${text.slice(0, 300)}`);
  return (text ? JSON.parse(text) : {}) as T;
}

function writeSecret(path: string, value: string) {
  writeFileSync(path, `${value}\n`, { mode: 0o600 });
  chmodSync(path, 0o600);
}

const html = (title: string, body: string) =>
  `<!doctype html><html lang="zh"><meta charset="utf-8"><title>${title}</title>` +
  `<style>body{font:15px/1.6 -apple-system,sans-serif;max-width:720px;margin:40px auto;padding:0 20px;color:#111}` +
  `table{border-collapse:collapse;width:100%}td,th{border-bottom:1px solid #ddd;padding:6px 8px;text-align:left}</style>` +
  `<h1>${title}</h1>${body}</html>`;

/** Forge's Markdown 产出 in 断线重连后消息重复: every block a document uses, a long code line and a long link. */
/** An answer with code: fences with their language, a diff, and one long enough to fold. */
const DEDUP_ANSWER = `去重放在收消息的入口。关键的改动：

\`\`\`diff
--- a/crates/chat-core/src/engine.rs
+++ b/crates/chat-core/src/engine.rs
@@ -41,3 +41,4 @@
 let events = fetch_since(last).await?;
-self.apply(events);
+let fresh = self.dedup.filter(events);
+self.apply(fresh);
\`\`\`

完整的去重模块，测试也一起补了：

\`\`\`rust
use std::collections::HashMap;

/// 每个话题记住见过的最大 seq。
#[derive(Default)]
pub struct Dedup {
    last_seq: HashMap<String, u64>,
    dropped: u64,
}

impl Dedup {
    pub fn new() -> Self {
        Self::default()
    }

    /// 同一个话题里 seq 只增不减：见过的直接丢掉。
    pub fn accept(&mut self, topic: &str, seq: u64) -> bool {
        let last = self.last_seq.entry(topic.to_string()).or_insert(0);
        if seq <= *last {
            self.dropped += 1;
            return false;
        }
        *last = seq;
        true
    }

    /// 重连时告诉服务端从哪里开始补。
    pub fn since(&self, topic: &str) -> u64 {
        self.last_seq.get(topic).copied().unwrap_or(0)
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replayed_message_is_dropped() {
        let mut d = Dedup::new();
        assert!(d.accept("t1", 1));
        assert!(d.accept("t1", 2));
        assert!(!d.accept("t1", 2));
        assert_eq!(d.since("t1"), 2);
        assert_eq!(d.dropped(), 1);
    }
}
\`\`\`
`;

/** A table a person attaches to a message: the timeline shows it in the table viewer. */
const REPRO_CSV = `次数,断线秒数,补拉条数,重复条数
1,12,3,0
2,35,8,1
3,41,11,1
4,60,20,2
5,90,34,3
`;

const RECONNECT_REVIEW_MD = `# 重连重复问题复盘

日期 2026-11-03。**结论：**重连后补拉的事件没有按 \`seq\` 去重，同一条消息会画两次。*修复已在 PR #61。*

## 1. 现象

- 断线超过 30 秒再连上，最近一条消息出现两次
- 只在**补拉**和**实时推送**同时到达时出现
  - 桌面端：每 10 次断线约 3 次
  - 手机端：没有复现

> 用户原话：「刚才那条消息怎么发了两遍？」

## 2. 原因

补拉的结果和实时推送走两条路，合并时只按 \`clientMsgId\` 去重，而补拉回来的事件 \`clientMsgId\` 为空：

\`\`\`rust
fn merge(events: Vec<Event>, seen: &mut HashSet<String>) -> Vec<Event> {
    events.into_iter().filter(|e| e.client_msg_id.as_ref().map_or(true, |id| seen.insert(id.clone()))).collect()
}
\`\`\`

## 3. 修复

| 改动 | 文件 | 说明 |
| --- | --- | --- |
| 按 seq 去重 | \`crates/chat-core/src/engine.rs\` | 补拉和推送合并前先比 seq |
| 断线重放测试 | \`crates/chat-core/tests/replay.rs\` | 重放 50 次，0 次重复 |

1. 合并前按 \`seq\` 排序
2. 跳过已经画过的 \`seq\`
3. 加断线重放的测试

\`\`\`mermaid
flowchart LR
  A[连接断开] --> B[重连]
  B --> C{见过这个 seq?}
  C -- 见过 --> D[丢掉]
  C -- 没见过 --> E[画出来]
\`\`\`

参考：[重连协议](https://example.com/docs/protocol#reconnect)，以及完整日志 https://example.com/logs/2026-11-03/reconnect-duplicate-messages-desktop-client-trace-0b7c9e2f4a1d8e6b3c5f7a9d1e2b4c6d8f0a.txt

## 4. 后续

- [x] 合并 PR #61
- [ ] 下个版本发出后再观察一周
`;

/** Ledger's two-way 产出: the page reads its data snapshot and sends each change back as an event. */
const BUDGET_PAGE = `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>11 月投放预算</title>
<style>
  ul { list-style: none; margin: 0 0 12px; padding: 0; }
  li { display: flex; gap: 8px; align-items: center; padding: 8px 0; border-bottom: 1px solid var(--tc-border, #8884); }
  li span:first-child { flex: 1; min-width: 0; }
  li b { min-width: 72px; text-align: right; font-variant-numeric: tabular-nums; }
  button { font: inherit; color: inherit; background: var(--tc-fill, #8882); border: 1px solid var(--tc-border, #8884);
    border-radius: 8px; padding: 2px 10px; }
  #total, #note { color: var(--tc-muted, #888); }
  #note { font-size: 12px; min-height: 18px; margin: 8px 0 0; }
</style>
</head>
<body>
<h2>11 月投放预算</h2>
<ul id="list"></ul>
<p id="total"></p>
<p id="note"></p>
<script>
  const tc = window.teamchat;
  const canEmit = !!(tc && tc.can.emit);
  const list = document.getElementById('list'), note = document.getElementById('note');
  const STEP = 5000;
  let channels = [], sending = false;
  const money = (n) => '¥' + n.toLocaleString('zh-CN');

  function draw() {
    list.replaceChildren(...channels.map((c) => {
      const li = document.createElement('li'), name = document.createElement('span'), value = document.createElement('b');
      name.textContent = c.name; value.textContent = money(c.amount);
      const step = (delta, label) => {
        const b = document.createElement('button');
        b.textContent = label; b.disabled = !canEmit || sending || c.amount + delta < 0;
        b.onclick = () => {
          const before = c.amount;
          c.amount += delta; sending = true; draw(); note.textContent = '';
          tc.emit('budget.set', { channel: c.id, amount: c.amount })
            .then(() => { note.textContent = '已提交，等 Ledger 确认。'; })
            .catch(() => { c.amount = before; note.textContent = '没有提交成功，再试一次。'; })
            .finally(() => { sending = false; draw(); });
        };
        return b;
      };
      li.append(name, step(-STEP, '−'), value, step(STEP, '+'));
      return li;
    }));
    document.getElementById('total').textContent = '合计 ' + money(channels.reduce((n, c) => n + c.amount, 0));
  }

  if (tc) tc.onData((data) => { channels = (data && data.channels) || []; draw(); });
</script>
</body>
</html>
`;

export async function seed(o: SeedOptions): Promise<Json> {
  const log = o.log ?? ((l: string) => console.log(l));
  const url = o.url.replace(/\/+$/, "");

  // --- members ---
  const boot = await call<{ token: string; member: { id: string }; group: { id: string } }>(url, "POST", "/v1/admin/bootstrap", {
    admin: o.adminSecret,
    body: { ownerName: "Joye" },
  });
  const owner = boot.token;
  writeSecret(join(o.out, "owner-token"), owner);

  // The owner's sign-in email, so a client's sign-in screens can be tried: ask for a code at
  // owner@example.com, then read it with `bun scripts/sandbox/email-code.ts`.
  await call(url, "POST", "/v1/me/email/code", { token: owner, body: { email: OWNER_EMAIL } });
  const sent = await call<{ codes: { code: string }[] }>(url, "GET", `/v1/admin/email-outbox?email=${encodeURIComponent(OWNER_EMAIL)}`, {
    admin: o.adminSecret,
  });
  await call(url, "POST", "/v1/me/email", { token: owner, body: { email: OWNER_EMAIL, code: sent.codes[0].code } });
  await call(url, "PUT", "/v1/me/password", { token: owner, body: { password: OWNER_PASSWORD } });
  await call(url, "PATCH", `/v1/members/${boot.member.id}`, { token: owner, body: { role: "负责人" } });
  const ids = { joye: boot.member.id } as Record<Key, string>;
  const tokens = { joye: owner } as Record<Key, string>;
  for (const h of HUMANS) {
    const invite = await call<{ code: string }>(url, "POST", "/v1/invites", {
      token: owner,
      body: { name: h.name, kind: "human", level: "member", role: h.role },
    });
    const r = await call<{ token: string; member: { id: string } }>(url, "POST", "/v1/auth/redeem", {
      body: { inviteCode: invite.code, deviceName: "sandbox" },
    });
    ids[h.key] = r.member.id;
    tokens[h.key] = r.token;
  }
  for (const b of BOTS) {
    const r = await call<{ token: string; member: { id: string } }>(url, "POST", "/v1/bots", {
      token: owner,
      body: { name: b.name, role: b.role, character: b.character },
    });
    ids[b.key] = r.member.id;
    tokens[b.key] = r.token;
  }
  log(`members: ${Object.keys(ids).length}`);

  // 身份 (design-roles): Joye is the 所有者 (bootstrap), 陈晨 a 管理员, the others 普通成员. The
  // tokens let the app be tried as each of them.
  await call(url, "PATCH", `/v1/members/${ids.chenchen}`, { token: owner, body: { level: "owner" } });
  writeSecret(join(o.out, "admin-token"), tokens.chenchen);
  writeSecret(join(o.out, "member-token"), tokens.xiaowang);
  // 从这里开始 (首页): 小林 joined just now with no 岗位 and no 话题, so the checklist shows.
  const fresh = await call<{ code: string }>(url, "POST", "/v1/invites", {
    token: owner,
    body: { name: "小林", kind: "human", level: "member" },
  });
  const newcomer = await call<{ token: string }>(url, "POST", "/v1/auth/redeem", {
    body: { inviteCode: fresh.code, deviceName: "sandbox" },
  });
  writeSecret(join(o.out, "newcomer-token"), newcomer.token);

  // 团队管理 samples: weekly budgets (Scout's is low, so its sample runs pass 80% and reach it:
  // 要注意 and 活动记录 show it), and an invite nobody accepted that ends in 36 hours.
  for (const [k, cents] of BUDGETS) {
    await call(url, "PATCH", `/v1/members/${ids[k]}`, { token: owner, body: { weeklyBudgetCents: cents } });
  }
  await call(url, "POST", "/v1/invites", { token: owner, body: { name: "Lina", kind: "human", level: "member", role: "运营", expiresInHours: 36 } });
  await call(url, "POST", "/v1/invites", { token: owner, body: { name: "周周", kind: "human", level: "member", role: "设计" } });
  log("budgets: 3 · invites: 2 pending");

  // --- 群 ---
  const group = async (name: string, purpose: string, members: Key[]) => {
    const { group: g } = await call<{ group: { id: string } }>(url, "POST", "/v1/groups", {
      token: owner,
      body: { name, memberIds: members.map((k) => ids[k]) },
    });
    await call(url, "PATCH", `/v1/groups/${g.id}`, { token: owner, body: { purpose } });
    return g.id;
  };
  const all = boot.group.id;
  for (const k of Object.keys(ids) as Key[]) {
    if (k !== "joye") await call(url, "POST", `/v1/groups/${all}/members`, { token: owner, body: { memberId: ids[k] } });
  }
  await call(url, "PATCH", `/v1/groups/${all}`, { token: owner, body: { purpose: "全员的周报和通知" } });
  const dev = await group("开发", "qqbot 和夹夹的开发", ["xiaowang", "alex", "chenchen", "jojo", "tata", "forge", "scout", "watch"]);
  const ops = await group("运维", "qqbot 和夹夹的上线、巡检和告警", ["alex", "jojo", "watch", "scout"]);
  const growth = await group("夹夹增长", "夹夹的增长、数据和社媒", ["lixue", "chenchen", "jojo", "pocket", "ledger", "taro", "tata"]);
  log("groups: 4");

  // --- one SDK connection per member who writes ---
  const bots = {} as Record<Key, Bot>;
  const as = async (k: Key) => {
    if (!bots[k]) {
      bots[k] = new Bot({ url, token: tokens[k], client: { name: "sandbox-seed", version: "1" }, logLevel: "warn", markRead: false });
      await bots[k].start();
    }
    return bots[k];
  };
  const topic = async (who: Key, groupId: string, title: string, body: string, mentions: Key[] = []): Promise<Required<Target>> => {
    const r = await (await as(who)).startTopic(groupId, { title, body, mentions: mentions.map((k) => ids[k]) });
    return { groupId, topicId: r.message.topicId };
  };
  const say = async (who: Key, t: Required<Target>, body: string, mentions: Key[] = []) =>
    (await as(who)).send(t, { body, mentions: mentions.map((k) => ids[k]) });
  const plan = (texts: string[], current: number, waiting = false) =>
    texts.map((text, i) => ({ text, state: i < current ? "done" : i === current ? (waiting ? "waiting" : "current") : "pending" }) as const);

  try {
    // 开发 / 断线重连后消息重复: done with proof, the PR waits on my review.
    const reconnect = await topic("joye", dev, "断线重连后消息重复", "@Forge 断线重连后同一条消息会出现两次，帮忙查一下", ["forge"]);
    {
      const forge = await as("forge");
      await forge.ack(reconnect.groupId, (await forge.history(reconnect.groupId, reconnect.topicId)).messages[0]?.id ?? "");
      await forge.setPlan(reconnect, plan(["复现问题", "定位重复原因", "写修复和测试", "开 PR"], 4));
      await say("forge", reconnect, "**原因：**重连后补拉的事件没有按 `seq` 去重。修复在 PR #61，加了断线重放的测试。");
      // Code in an answer (language names, highlighting, a long fence folded) and a table a
      // person attaches (shown in its viewer, like a 产出 of that kind).
      await say("forge", reconnect, DEDUP_ANSWER);
      const me = await as("joye");
      const repro = await me.uploadFile({ ...reconnect, name: "复现记录.csv", mime: "text/csv", data: new TextEncoder().encode(REPRO_CSV) });
      await me.send(reconnect, { body: "我这边复现的记录，断得越久重复越多。", attachments: [repro] });
      // A Markdown 产出 (a file, not a page): the 产出 pane and page read it in place.
      const md = new TextEncoder().encode(RECONNECT_REVIEW_MD);
      const review = await forge.http.uploadFile({ ...reconnect, name: "重连重复问题复盘.md", mime: "text/markdown", data: md });
      const reviewDoc = await forge.http.createArtifact({
        ...reconnect,
        title: "重连重复问题复盘",
        kind: "file",
        entry: "重连重复问题复盘.md",
        files: [{ path: "重连重复问题复盘.md", fileId: review.fileId }],
      });
      // Screenshots as a member uploads them (no size in pixels): the card's 证据 thumbnails,
      // which open full size in the image viewer.
      const shot = async (name: string, w: number, h: number, p: number) =>
        (await forge.http.uploadFile({ ...reconnect, name, mime: "image/png", data: picture(w, h, p) })).fileId;
      const before = await shot("修复前-重复两次.png", 1440, 900, 3);
      const after = await shot("修复后-断线重放.png", 1440, 900, 5);
      await forge.done(reconnect, {
        title: "修好了：重连后不再重复",
        summary: "补拉事件时按 seq 去重；断线重放 50 次没有再出现重复。",
        evidence: [
          { label: "修复前：同一条消息出现两次", state: "fail", fileId: before },
          { label: "修复后：断线重放 50 次", state: "pass", fileId: after },
          { label: "单元测试 214 个", state: "pass" },
          { label: "断线重放 50 次", state: "pass", detail: "0 次重复" },
        ],
        refs: [
          { label: "PR #61", target: { kind: "pr", url: "https://example.com/qqbot/pull/61", number: 61, state: "open" } },
          { label: "重连重复问题复盘", target: { kind: "artifact", artifactId: reviewDoc.artifact.id, version: reviewDoc.version.version } },
        ],
      });
      await forge.send(reconnect, {
        cardV2: approvalCard({ title: "合并 PR #61？", text: "改了 3 个文件，测试全过。", from: [ids.joye], approveLabel: "合并" }),
      });
      await forge.updateTopic(reconnect.groupId, reconnect.topicId, { status: "waiting_review", waitingOn: [ids.joye] });
    }

    // 开发 / 话题列表虚拟滚动: Forge is at it, 3 of 5.
    const virtual = await topic("xiaowang", dev, "话题列表虚拟滚动", "@Forge 话题超过 1000 个时列表很卡，能做成虚拟滚动吗", ["forge"]);
    {
      const forge = await as("forge");
      await forge.updateTopic(virtual.groupId, virtual.topicId, { status: "in_progress", ownerId: ids.forge });
      await forge.setPlan(virtual, plan(["量一下现在的帧率", "换成按需渲染", "跑一万条消息的压测", "补测试", "开 PR"], 2));
      await say("forge", virtual, "按需渲染已经换好，现在在跑一万条的压测。");
    }

    // 开发 / 登录页支持邀请码: Forge asks me to choose.
    const invite = await topic("tata", dev, "登录页支持邀请码", "登录页要能直接输入邀请码，@Forge 来做", ["forge"]);
    {
      const forge = await as("forge");
      await forge.setPlan(invite, plan(["画两版输入框", "等 Joye 选", "实现", "验收"], 1, true));
      await forge.send(invite, {
        cardV2: decisionCard({
          title: "邀请码输入框用哪一版？",
          text: "A 是一整个输入框，B 是分成两段 XXXX-XXXX。",
          from: [ids.joye],
          record: true,
          options: [
            { id: "a", label: "A：一整个输入框" },
            { id: "b", label: "B：分两段" },
          ],
        }),
      });
      await forge.updateTopic(invite.groupId, invite.topicId, { status: "waiting_answer", waitingOn: [ids.joye] });
    }

    // 开发 / 搜索支持中文两字词: waits on 小王.
    const search = await topic("alex", dev, "搜索支持中文两字词", "搜「重连」搜不到，两字词好像没有分出来", []);
    await say("forge", search, "分词已经改好并验收。@小王 前端的高亮也要跟着改，你看一下？", ["xiaowang"]);
    await (await as("forge")).updateTopic(search.groupId, search.topicId, { status: "blocked", waitingOn: [ids.xiaowang] });

    // 开发 / 应用内更新: done.
    const updates = await topic("joye", dev, "应用内更新", "@Forge 启动时检查新版本，下载后重启生效", ["forge"]);
    {
      const forge = await as("forge");
      await forge.setPlan(updates, plan(["检查新版本", "下载和校验", "重启后生效"], 3));
      await forge.done(updates, {
        title: "应用内更新做好了",
        summary: "启动时检查新版本，下载并校验后提示重启。",
        evidence: [{ label: "签名校验", state: "pass" }, { label: "断网时不打扰", state: "pass" }],
      });
      await (await as("joye")).react(updates.groupId, (await forge.history(updates.groupId, updates.topicId)).messages[0]!.id, "🎉");
      await forge.updateTopic(updates.groupId, updates.topicId, { status: "done" });
    }

    // 开发 群聊.
    await (await as("joye")).send({ groupId: dev, topicId: mainTopicId(dev) }, { body: "这周先把重连和邀请码收掉，下周发版。" });
    await (await as("xiaowang")).send({ groupId: dev, topicId: mainTopicId(dev) }, { body: "收到 👌" });

    // 运维 / qqbot v2.14 上线: Watch asks me to approve the release.
    const release = await topic("watch", ops, "qqbot v2.14 上线", "v2.14 在 staging 验收通过，准备上线。");
    {
      const watch = await as("watch");
      await watch.setPlan(release, plan(["staging 验收", "等 Joye 批准", "灰度 10%", "全量"], 1, true));
      await watch.send(release, {
        cardV2: approvalCard({
          title: "批准 qqbot v2.14 上线？",
          text: "先灰度 10%，30 分钟没有告警再全量。",
          from: [ids.joye],
          approveLabel: "批准上线",
          irreversible: { verb: "上线", target: "qqbot v2.14 到正式环境", consequence: "所有用户会收到新版本" },
          confirm: { title: "确定上线 v2.14？", body: "上线后会通知所有用户。" },
        }),
      });
      await watch.updateTopic(release.groupId, release.topicId, { status: "waiting_review", waitingOn: [ids.joye] });
    }

    // 运维 / staging 每日巡检: Scout, done with metrics.
    const patrol = await topic("scout", ops, "staging 每日巡检", "今天的巡检开始。");
    {
      const scout = await as("scout");
      await scout.setPlan(patrol, plan(["接口健康", "登录流程", "消息收发"], 3));
      await scout.done(patrol, {
        title: "巡检通过",
        summary: "三项全部通过，接口 p95 比昨天快 12%。",
        metrics: [
          { label: "接口 p95", value: 182, unit: "ms", delta: -12, better: "down" },
          { label: "错误率", value: 0.02, unit: "%" },
        ],
        evidence: [
          { label: "接口健康", state: "pass" },
          { label: "登录流程", state: "pass" },
          { label: "消息收发", state: "pass" },
        ],
      });
      await scout.updateTopic(patrol.groupId, patrol.topicId, { status: "done" });
    }

    // 夹夹增长 / 夹夹 3.0 宣传: Taro's draft waits on me.
    const promo = await topic("lixue", growth, "夹夹 3.0 宣传", "@Taro 3.0 下周上线，准备一条微博", ["taro"]);
    {
      const taro = await as("taro");
      await taro.setPlan(promo, plan(["写文案", "等 Joye 改稿", "配图", "定时发布"], 1, true));
      await taro.send(promo, {
        cardV2: draftCard({
          title: "微博文案，改好就发",
          from: [ids.joye],
          draft: "夹夹 3.0 来了：会自己整理相册，还能一句话找到去年夏天的照片。下周三上线 🎉",
          sendLabel: "就这样发",
        }),
      });
      await taro.updateTopic(promo.groupId, promo.topicId, { status: "waiting_answer", waitingOn: [ids.joye] });
    }

    // 夹夹增长 / 10 月数据月报: Ledger's 产出 and a done card that points at it.
    const report = await topic("joye", growth, "10 月数据月报", "@Ledger 出一份 10 月的数据月报", ["ledger"]);
    {
      const ledger = await as("ledger");
      await ledger.setPlan(report, plan(["拉数据", "做表", "写结论"], 2));
      const page = await ledger.http.publishHtml({
        ...report,
        title: "10 月数据月报",
        html: html(
          "10 月数据月报",
          "<p>日活 4.2 万，比 9 月多 18%。新增主要来自相册整理。</p>" +
            "<table><tr><th>指标</th><th>9 月</th><th>10 月</th></tr>" +
            "<tr><td>日活</td><td>3.6 万</td><td>4.2 万</td></tr>" +
            "<tr><td>次日留存</td><td>41%</td><td>44%</td></tr>" +
            "<tr><td>付费转化</td><td>2.1%</td><td>2.4%</td></tr></table>",
        ),
        note: "第一版",
      });
      await ledger.done(report, {
        title: "10 月月报做好了",
        summary: "日活 4.2 万，比 9 月多 18%；留存和付费都在涨。",
        metrics: [{ label: "日活", value: 42000, delta: 18, better: "up" }],
        refs: [{ label: "10 月数据月报", target: { kind: "artifact", artifactId: page.artifact.id, version: page.version.version } }],
      });
      await ledger.updateTopic(report.groupId, report.topicId, { status: "done" });
    }

    // 夹夹增长 / 11 月投放预算: a Card v2.1 (a row of metrics, a chart, a decision) and a two-way
    // page with its declared events and a first data snapshot.
    const budget = await topic("joye", growth, "11 月投放预算", "@Ledger 看下 10 月各渠道的效果，11 月预算怎么分", ["ledger"]);
    {
      const ledger = await as("ledger");
      await ledger.setPlan(budget, plan(["拉各渠道数据", "做预算试算", "等 Joye 定方案"], 2, true));
      const page = await ledger.http.publishHtml({
        ...budget,
        title: "11 月投放预算",
        html: BUDGET_PAGE,
        note: "第一版",
        events: [
          {
            name: "budget.set",
            kind: "emit",
            label: "调整渠道预算",
            schema: { type: "object", properties: { channel: { type: "string", maxLength: 32 }, amount: { type: "number" } }, required: ["channel", "amount"] },
          },
        ],
        data: {
          channels: [
            { id: "weibo", name: "微博", amount: 40000 },
            { id: "xhs", name: "小红书", amount: 45000 },
            { id: "search", name: "搜索广告", amount: 15000 },
          ],
        },
        preview: {
          title: "11 月投放预算",
          summary: "按渠道调整预算，改动提交给 Ledger 确认。",
          metrics: [
            { label: "总预算", value: "¥100,000" },
            { label: "渠道", value: "3 个" },
          ],
        },
      });
      await ledger.send(budget, {
        cardV2: composeCard({
          intent: "ask",
          title: "11 月预算怎么分？",
          summary: "小红书的获客成本最低，建议把预算往那边挪。",
          ask: { from: [ids.joye], promise: "你定之前，我不会改投放计划。" },
          blocks: [
            blocks.row("numbers", [
              blocks.metric({ id: "spend", label: "10 月花费", value: 92000, unit: "元", delta: 8, better: "down" }),
              blocks.metric({ id: "signups", label: "新增用户", value: 6400, delta: 21, better: "up" }),
              blocks.metric({ id: "cost", label: "获客成本", value: 14.4, unit: "元", delta: -11, better: "down" }),
            ]),
            blocks.chart({
              id: "trend",
              kind: "line",
              label: "各渠道每周新增",
              x: ["第 1 周", "第 2 周", "第 3 周", "第 4 周"],
              series: [
                { id: "weibo", name: "微博", values: [480, 520, 570, 540] },
                { id: "xhs", name: "小红书", values: [560, 700, 860, 980] },
                { id: "search", name: "搜索广告", values: [290, 300, 300, 300] },
              ],
              summary: "小红书四周一直在涨，微博和搜索广告基本持平。",
              events: ["chart.select"],
            }),
            blocks.decision({
              id: "plan",
              label: "选一个方案",
              required: true,
              default: ["shift"],
              options: [
                { id: "shift", label: "往小红书挪 2 万", detail: "微博 4 万，小红书 4.5 万，搜索 1.5 万", recommended: true },
                { id: "keep", label: "保持 10 月的分配" },
              ],
            }),
            blocks.ref({ id: "sheet", label: "11 月投放预算", target: { kind: "artifact", artifactId: page.artifact.id, version: page.version.version } }),
          ],
          actions: [{ id: "confirm", label: "就这样", style: "primary", kind: "submit", inputs: ["plan"] }],
        }),
      });
      await ledger.updateTopic(budget.groupId, budget.topicId, { status: "waiting_answer", waitingOn: [ids.joye] });
    }

    // 夹夹增长 / 夹夹 4.0 需求: Tata asks 李雪 to fill a form (waits on someone else).
    const needs = await topic("tata", growth, "夹夹 4.0 需求", "收集一下用户最想要的功能。");
    await (await as("tata")).send(needs, {
      cardV2: formCard({
        title: "4.0 用户反馈汇总",
        from: [ids.lixue],
        inputs: [
          { id: "top", kind: "text", label: "呼声最高的功能", required: true },
          { id: "count", kind: "number", label: "提到的用户数" },
        ],
      }),
    });
    await (await as("tata")).updateTopic(needs.groupId, needs.topicId, { status: "waiting_answer", waitingOn: [ids.lixue] });

    // 全员 / 本周周报: Pocket's 产出.
    const weekly = await topic("pocket", all, "本周周报", "本周周报已经整理好。");
    {
      const pocket = await as("pocket");
      await pocket.setPlan(weekly, plan(["收集各群进展", "写周报"], 2));
      const page = await pocket.http.publishHtml({
        ...weekly,
        title: "本周周报",
        html: html("本周周报", "<ul><li>开发：重连重复已修，等合并</li><li>运维：v2.14 等批准上线</li><li>增长：10 月日活 +18%</li></ul>"),
      });
      await pocket.done(weekly, {
        title: "周报",
        summary: "三个群的进展都在里面。",
        refs: [{ label: "本周周报", target: { kind: "artifact", artifactId: page.artifact.id } }],
      });
      await pocket.updateTopic(weekly.groupId, weekly.topicId, { status: "done" });
    }

    // 夹夹增长 / 3.0 宣传图: pictures in every layout (one, three, four, eleven).
    const art = await topic("chenchen", growth, "3.0 宣传图", "海报出了三版，大家看看哪版好", []);
    {
      const pics = async (who: Key, specs: [number, number, number, boolean?][], prefix: string) => {
        const bot = await as(who);
        const refs = [];
        for (const [i, [w, h, p, phone]] of specs.entries()) {
          refs.push(
            await bot.uploadFile({ ...art, name: `${prefix}-${i + 1}.png`, mime: "image/png", data: picture(w, h, p, phone), width: w, height: h }),
          );
        }
        return refs;
      };
      await (await as("chenchen")).send(art, {
        body: "A 竖版、B 方图、C 横版",
        attachments: await pics("chenchen", [[900, 1200, 0], [1000, 1000, 1], [1200, 800, 2]], "海报"),
      });
      await say("joye", art, "A 版好看，主色再亮一点");
      await (await as("chenchen")).send(art, {
        body: "改好了，顺便出了首页横幅",
        attachments: await pics("chenchen", [[1600, 900, 3]], "首页横幅"),
      });
      await (await as("taro")).send(art, {
        body: "微博配图四宫格",
        attachments: await pics("taro", [[800, 800, 4], [800, 800, 5], [800, 800, 6], [800, 800, 7]], "微博配图"),
      });
      await (await as("chenchen")).send(art, {
        body: "App Store 截图 11 张，按顺序",
        attachments: await pics(
          "chenchen",
          Array.from({ length: 11 }, (_, i) => [390, 844, i, true] as [number, number, number, boolean]),
          "截图",
        ),
      });
    }

    // Decisions recorded by hand.
    await call(url, "POST", `/v1/groups/${dev}/decisions`, { token: owner, body: { text: "登录只用邀请码，不做手机号" } });
    await call(url, "POST", `/v1/groups/${growth}/decisions`, { token: owner, body: { text: "日活按去重设备算", topicId: report.topicId } });

    // 私聊: a 话题 in each.
    const jojoDm = (await (await as("jojo")).http.dm(ids.joye)).group;
    await topic("jojo", jojoDm.id, "今天的待办", "早上好！今天有 3 件事等你：PR #61、v2.14 上线和一条微博文案。");
    const xwDm = (await (await as("xiaowang")).http.dm(ids.joye)).group;
    await topic("xiaowang", xwDm.id, "搜索高亮", "Joye，高亮那块我下午看。");

    // 开发 / 设置页深色模式: an order a person wrote (按顺序做, design-relay §3.6): Forge writes,
    // Scout checks, Forge finishes. The server reads the arrows and moves the order on; a server
    // that refuses the order (a member cannot take it there) gets the same work as one request.
    try {
      await topic("joye", dev, "设置页深色模式", "@Forge 写 → @Scout 审 → @Forge 按意见改\n给设置页加深色模式", ["forge", "scout"]);
    } catch (e) {
      log(`order refused (${e instanceof Error ? e.message.slice(0, 80) : "error"}), sent as one request`);
      await topic("joye", dev, "设置页深色模式", "@Forge 给设置页加深色模式，做完请 @Scout 审一下", ["forge", "scout"]);
    }
    log("topics: 17");

    const machineId = await seedMachine(o, owner, ids, { dev, growth });
    // 电脑 with ownership (design-roles 3.3): 小王 (a 普通成员) adds his own computer, and his
    // work for Forge runs there in his code folder. It never connects: it shows offline.
    const own = await call<{ machine: { id: string } }>(url, "POST", "/v1/machines", {
      token: tokens.xiaowang,
      body: { name: "小王的 MacBook", labels: ["mac"], personal: true, note: "个人电脑，日常前端调试用" },
    });
    await call(url, "PUT", `/v1/machines/${own.machine.id}/bots/${ids.forge}`, {
      token: tokens.xiaowang,
      body: { repoPath: "~/code/qqbot" },
    });
    log("personal computer: 小王的 MacBook");
    const out ={ url, members: ids, groups: { all, dev, ops, growth }, machineId, seededAt: Date.now() };
    writeFileSync(join(o.out, "seed.json"), `${JSON.stringify(out, null, 2)}\n`);
    return out;
  } finally {
    await Promise.all(Object.values(bots).map((b) => b.stop()));
  }
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const flag = (n: string) => {
    const i = args.indexOf(n);
    return i >= 0 ? args[i + 1] : undefined;
  };
  const url = flag("--url");
  const secretFile = flag("--admin-secret-file");
  const out = flag("--out");
  if (!url || !secretFile || !out) {
    console.error("usage: bun scripts/sandbox/seed.ts --url <url> --admin-secret-file <file> --out <dir>");
    process.exit(2);
  }
  await seed({ url, adminSecret: readFileSync(secretFile, "utf8").trim(), out });
  console.log("seeded");
}
