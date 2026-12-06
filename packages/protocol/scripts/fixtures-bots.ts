// Bot run and machine fixtures. Called by gen-fixtures.ts. The machine frames come from the
// daemon's golden files (apps/daemon/tests/fixtures/machine/*.jsonl), so both sides share them.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { monitorHomes } from "./fixtures-homes.ts";

type Obj = Record<string, unknown>;
export type BotsCtx = {
  ok: (path: string, kind: string, value: unknown, description?: string) => void;
  bad: (path: string, kind: string, value: unknown, description: string) => void;
  T0: number;
  ID: Record<string, string>;
  base: Obj;
};

function lines(name: string): Obj[] {
  const p = join(import.meta.dir, "../../../apps/daemon/tests/fixtures/machine", name);
  return readFileSync(p, "utf8")
    .split("\n")
    .filter((l) => l.trim() !== "")
    .map((l) => JSON.parse(l) as Obj);
}

export function addBotsFixtures({ ok, bad, T0, ID, base }: BotsCtx) {
  const R = { run: "01JBX0RUN000000000000000AU", machine: "01JBX0MACHINE00000000000AV" };

  // Machine protocol frames (daemon golden files).
  const counts = new Map<string, number>();
  for (const [file, kind, dir] of [["up.jsonl", "MachineUpFrame", "up"], ["down.jsonl", "MachineDownFrame", "down"]] as const) {
    for (const f of lines(file)) {
      const t = String(f.t);
      const n = (counts.get(`${dir}:${t}`) ?? 0) + 1;
      counts.set(`${dir}:${t}`, n);
      ok(`machine/${dir}-${t}${n > 1 ? `-${n}` : ""}.json`, kind, f, "daemon golden frame");
      if (t === "run.event") {
        const ev = f.event as Obj;
        ok(`machine/run-event-${ev.type}${n > 1 ? `-${n}` : ""}.json`, "RunEvent", ev);
      }
    }
  }
  bad("machine/up-hello-wrong-protocol.json", "MachineUpFrame", { ...lines("up.jsonl")[0], protocol: 2 }, "unknown machine protocol");
  bad("machine/down-run-assign-missing-lease.json", "MachineDownFrame", { t: "run.assign", runId: "r1", botMemberId: ID.bot, groupId: ID.general, topicId: ID.topic, runtime: "codex", prompt: "x", envAllowlist: [] }, "missing leaseMs");

  // Runs
  const run = {
    id: R.run,
    botId: ID.bot,
    groupId: ID.general,
    topicId: ID.topic,
    machineId: R.machine,
    status: "done",
    requestedBy: ID.owner,
    createdAt: T0 + 10_000,
    startedAt: T0 + 11_000,
    endedAt: T0 + 70_000,
    updatedAt: T0 + 70_000,
    summary: "修好了 sync 测试",
  };
  const created = { id: R.run, botId: ID.bot, groupId: ID.general, topicId: ID.topic, status: "created", createdAt: T0, updatedAt: T0 };
  ok("entities/bot-run.json", "BotRun", run);
  ok("entities/bot-run-created.json", "BotRun", created, "no machine yet");
  bad("entities/bot-run-bad-status.json", "BotRun", { ...created, status: "sleeping" }, "unknown run status");
  ok("events/run.updated.json", "Event", { ...base, actorId: ID.bot, type: "run.updated", data: { run } });
  ok("events/run.updated-waiting.json", "Event", { ...base, actorId: ID.bot, type: "run.updated", data: { run: { ...run, status: "waiting", endedAt: undefined, summary: undefined } } }, "the run asked a question", );

  // Run plans
  const plan = [
    { text: "写标题和正文", state: "done" },
    { text: "生成 3 张配图", state: "done" },
    { text: "等 Joye 确认", state: "waiting" },
    { text: "周四 20:00 发出", state: "pending" },
  ];
  const planned = { ...created, status: "running", startedAt: T0, plan, updatedAt: T0 + 5_000 };
  ok("entities/bot-run-plan.json", "BotRun", planned, "an external bot's run with a plan, no machine");
  bad("entities/bot-run-plan-bad-state.json", "BotRun", { ...planned, plan: [{ text: "x", state: "skipped" }] }, "unknown plan state");
  ok("events/run.updated-plan.json", "Event", { ...base, actorId: ID.bot, type: "run.updated", data: { run: planned } }, "a plan update replaces the whole plan");
  ok("entities/run-plan.json", "RunPlan", plan);
  ok("entities/run-plan-empty.json", "RunPlan", [], "clears the plan");
  ok("http/start-run-request.json", "StartRunRequest", { groupId: ID.general, topicId: ID.topic, plan });
  ok("http/start-run-request-minimal.json", "StartRunRequest", { groupId: ID.general, topicId: ID.topic });
  bad("http/start-run-request-missing-topic.json", "StartRunRequest", { groupId: ID.general }, "missing topicId");
  ok("http/set-run-plan-request.json", "SetRunPlanRequest", { plan });
  ok("http/set-run-plan-request-clear.json", "SetRunPlanRequest", { plan: [] }, "an empty plan clears it");
  ok("http/set-run-plan-request-text-max.json", "SetRunPlanRequest", { plan: [{ text: "字".repeat(200), state: "current" }] }, "200 code points");
  bad("http/set-run-plan-request-text-too-long.json", "SetRunPlanRequest", { plan: [{ text: "字".repeat(201), state: "current" }] }, "item text over 200 code points");
  bad("http/set-run-plan-request-empty-text.json", "SetRunPlanRequest", { plan: [{ text: "", state: "pending" }] }, "empty item text");
  bad("http/set-run-plan-request-bad-state.json", "SetRunPlanRequest", { plan: [{ text: "x", state: "in_progress" }] }, "provider state names are not plan states");
  bad("http/set-run-plan-request-too-many.json", "SetRunPlanRequest", { plan: Array.from({ length: 31 }, (_, i) => ({ text: `step ${i + 1}`, state: "pending" })) }, "more than 30 items");
  bad("http/set-run-plan-request-missing-plan.json", "SetRunPlanRequest", {}, "missing plan");
  ok("http/end-run-request.json", "EndRunRequest", { status: "done", summary: "已排期，周四 20:00 发出" });
  ok("http/end-run-request-minimal.json", "EndRunRequest", { status: "failed" });
  bad("http/end-run-request-running.json", "EndRunRequest", { status: "running" }, "only done, failed or cancelled end a run");

  const entries = [
    { t: "run.event", runId: R.run, seq: 1, at: T0 + 11_000, event: { type: "status", state: "running" } },
    { t: "run.event", runId: R.run, seq: 2, at: T0 + 12_000, event: { type: "tool.call", itemId: "c1", tool: "bash", title: "cargo test", input: { command: "cargo test" } } },
    { t: "run.done", runId: R.run, seq: 3, at: T0 + 70_000, status: "succeeded", exitCode: 0, resultText: "修好了", summary: "修好了", durationMs: 59_000, usage: { inputTokens: 100, outputTokens: 20 } },
    { t: "run.session", runId: R.run, seq: 4, at: T0 + 71_000, ok: true, source: "cli", bytes: 1000, gzipBytes: 300 },
  ];
  ok("entities/run-log-entry.json", "RunLogEntry", entries[1]);
  bad("entities/run-log-entry-hello.json", "RunLogEntry", lines("up.jsonl")[0], "hello is not a run log entry");
  ok("http/run-events-response.json", "RunEventsResponse", { run, entries, hasMore: false, lastSeq: 4 });
  ok("http/run-events-response-empty.json", "RunEventsResponse", { run: created, entries: [], hasMore: false, lastSeq: 0 });

  // Run context
  const manifest = { resumed: false, chars: 1830, firstSeq: 1, lastSeq: 212, messages: 41, omitted: 170, files: 2, cards: 1, refs: 0 };
  ok("http/run-context.json", "RunContext", { prompt: "You are 小克, a member of a team chat. …", manifest });
  ok("http/run-context-resumed.json", "RunContext", { prompt: "Request from 张三:\n继续", manifest: { resumed: true, chars: 0, messages: 0, omitted: 0, files: 0, cards: 0, refs: 0 } }, "nothing new since the last run");
  bad("http/run-context-missing-manifest.json", "RunContext", { prompt: "x" }, "manifest is required");
  const cm = { id: ID.msg, seq: 150, authorId: ID.owner, authorName: "张三", at: T0, text: `[#150 m ${ID.msg} · 张三 · 11-08 14:02] 看下这张图\n  [file f 01JBX0FILE00000000000000AA · 设计稿.png · image/png · 210 KB · 1280×720]` };
  ok("http/topic-history-response.json", "TopicHistoryResponse", { messages: [cm], hasMore: true });
  ok("http/topic-message-response.json", "TopicMessageResponse", { message: cm });
  ok("http/context-search-response.json", "ContextSearchResponse", { hits: [{ messageId: ID.msg, topicId: ID.topic, topicTitle: "发布", seq: 150, authorName: "张三", at: T0, snippet: "看下这张图" }] });
  bad("http/context-search-response-missing-snippet.json", "ContextSearchResponse", { hits: [{ messageId: ID.msg, topicId: ID.topic, seq: 1, authorName: "x", at: T0 }] }, "snippet is required");
  // What a run reads of its group (chat-run artifact, card, decisions, member, topic state)
  const art = { id: "01JBX0ART000000000000000AH", groupId: ID.general, topicId: ID.topic, title: "上线方案", kind: "file", currentVersion: 2, createdBy: ID.bot, createdAt: T0, updatedAt: T0 + 60_000 };
  const artFile = { path: "plan.md", fileId: "01JBX0FILE00000000000000AA", size: 1200, mime: "text/markdown" };
  const artV2 = { artifactId: art.id, version: 2, entry: "plan.md", files: [artFile], note: "改了回滚步骤", createdBy: ID.bot, createdAt: T0 + 60_000 };
  const artV1 = { artifactId: art.id, version: 1, entry: "plan.md", files: [artFile], createdBy: ID.bot, createdAt: T0 };
  ok("http/run-artifacts-response.json", "RunArtifactsResponse", { artifacts: [art] });
  ok("http/run-artifact-response.json", "RunArtifactResponse", { artifact: art, versions: [artV2, artV1], version: 2, text: "# 上线方案\n1. 先灰度 10%" });
  ok("http/run-artifact-response-binary.json", "RunArtifactResponse", { artifact: { ...art, kind: "html" }, versions: [artV1], version: 1 }, "the entry is not text: no text, read the files by id");
  const cardDoc = { v: 2, rev: 1, intent: "ask", title: "选上线时间", fallback: "选上线时间", blocks: [] };
  ok("http/run-card-response.json", "RunCardResponse", { topicId: ID.topic, message: cm, card: cardDoc, ask: { status: "open", from: ["张三"] }, answers: [{ actorId: ID.alice, actorName: "Alice", at: T0, value: "fri" }] });
  ok("http/run-card-response-no-answers.json", "RunCardResponse", { topicId: ID.topic, message: cm, card: cardDoc, answers: [], answerCount: 3 }, "a private card: only the count");
  bad("http/run-card-response-missing-answers.json", "RunCardResponse", { topicId: ID.topic, message: cm, card: cardDoc }, "answers is required");
  const runDecision = { seq: 52, messageId: ID.msg, topicId: ID.topic, rev: 1, title: "发布吗？", actionId: "ship", actionLabel: "发布", answeredBy: ID.alice, answeredAt: T0, answeredByName: "Alice" };
  ok("http/run-decisions-response.json", "RunDecisionsResponse", { decisions: [runDecision], hasMore: false });
  ok("http/run-decisions-response-recorded.json", "RunDecisionsResponse", { decisions: [], hasMore: false, recorded: [{ id: "01JBX0DEC000000000000000AJ", seq: 60, topicId: null, text: "周五不发版", recordedBy: ID.owner, recordedAt: T0, recordedByName: "张三" }] }, "decisions recorded by hand");
  bad("http/run-decisions-response-missing-name.json", "RunDecisionsResponse", { decisions: [{ ...runDecision, answeredByName: undefined }], hasMore: false }, "answeredByName is required");
  ok("http/run-members-response.json", "RunMembersResponse", { members: [{ id: ID.owner, name: "张三", role: "产品负责人", ai: false }, { id: ID.bot, name: "小克", ai: true }] });
  bad("http/run-members-response-missing-ai.json", "RunMembersResponse", { members: [{ id: ID.owner, name: "张三" }] }, "ai is required");
  ok("http/topic-state-response.json", "TopicStateResponse", { topicId: ID.topic, title: "发布", text: "话题「发布」\n产出：上线方案 v2" });
  ok("http/topic-state-response-other-group.json", "TopicStateResponse", { topicId: ID.topic, groupId: ID.general, groupName: "产品", title: "发布", text: "话题「发布」" }, "a topic of another group the run may read");
  ok("http/context-search-response-other-group.json", "ContextSearchResponse", { hits: [{ messageId: ID.msg, topicId: ID.topic, seq: 3, authorName: "张三", at: T0, snippet: "导出格式", groupId: ID.general, groupName: "产品" }] }, "search --all: a hit of another group");
  ok("http/run-card-response-other-group.json", "RunCardResponse", { topicId: ID.topic, groupId: ID.general, groupName: "产品", message: cm, card: cardDoc, answers: [] }, "a card of another group the run may read");
  ok("http/run-groups-response.json", "RunGroupsResponse", { groups: [{ id: ID.dm, name: "张三", kind: "dm", current: true }, { id: ID.general, name: "产品", kind: "group", purpose: "需求和排期", current: false }] });
  bad("http/run-groups-response-missing-current.json", "RunGroupsResponse", { groups: [{ id: ID.general, name: "产品", kind: "group" }] }, "current is required");
  bad("http/run-groups-response-bad-kind.json", "RunGroupsResponse", { groups: [{ id: ID.general, name: "产品", kind: "team", current: false }] }, "kind is group or dm");

  // Runner-backed bots
  ok("http/set-bot-runner-request.json", "SetBotRunnerRequest", { runtime: "codex", labels: ["mac", "main"], repo: { url: "https://github.com/Joye-Co/team-chat" }, baseBranch: "main", model: "gpt-5.5", envAllowlist: ["GITHUB_TOKEN"] });
  ok("http/set-bot-runner-request-minimal.json", "SetBotRunnerRequest", { runtime: "claude" }, "scratch folder, any machine");
  bad("http/set-bot-runner-request-missing-runtime.json", "SetBotRunnerRequest", { labels: ["mac"] }, "missing runtime");
  ok("http/bot-runner.json", "BotRunner", { botId: ID.bot, runtime: "codex", labels: ["mac"], repo: { path: "/Users/me/code/team-chat" }, baseBranch: "main", envAllowlist: [], enabled: true, updatedAt: T0 });

  // Machines
  const hello = lines("up.jsonl")[0] as { machine: Obj; health: Obj; clis: Obj[] };
  const machine = {
    id: R.machine,
    name: "mac-mini",
    labels: ["mac", "main"],
    createdBy: ID.owner,
    createdAt: T0,
    connected: true,
    healthy: true,
    lastHeartbeatAt: T0 + 30_000,
    daemonVersion: "0.1.0",
    os: "macos",
    arch: "aarch64",
    maxParallelRuns: 2,
    health: hello.health,
    clis: hello.clis,
    runningRuns: [R.run],
  };
  const offline = { id: R.machine, name: "laptop", labels: [], createdBy: ID.owner, createdAt: T0, connected: false, healthy: false, runningRuns: [] };
  ok("entities/machine.json", "Machine", machine);
  ok("entities/machine-never-connected.json", "Machine", offline, "made, daemon never connected");
  // Machine monitor (owners)
  const series = (vals: (number | null)[]) => vals;
  const monitor = {
    machine: { id: R.machine, name: "runner-1", connected: true, lastHeartbeatAt: T0, connectedAt: T0 - 10_800_000, daemonVersion: "1.2.7", os: "linux", arch: "x86_64" },
    sampledAt: T0 - 400,
    host: { cpuPct: 62.4, cpuThreads: 12, load1: 7.4, memTotalBytes: 67216998400, memAvailableBytes: 28883582976, memVmBytes: 31567822438, diskTotalBytes: 996000000000, diskFreeBytes: 896000000000, netRxBps: 3565158.5, netTxBps: 1153433.5, uptimeSecs: 10800 },
    series: { range: "1h", from: T0 - 3_600_000, stepMs: 60_000, cpuPct: series([22.5, null, 61.5]), memPct: series([40.5, null, 57.1]), diskPct: series([9.5, null, 10.1]), netRxBps: series([4000.5, null, 3565158.5]), netTxBps: series([1000.5, null, 1153433.5]) },
    capacity: { slots: 34, running: 23, canTake: 11, avgVmBytes: 1395864371, reserveBytes: 12884901888 },
    boot: { avgMs: 1300, maxMs: 2100, samples: 50 },
    queue: { count: 4, oldestAt: T0 - 130_000 },
    today: { finished: 186, succeeded: 175, failed: 11, finishedYesterday: 163, tokens: 14100000 },
    clis: [
      { runtime: "claude", kind: "claude", available: true, version: "2.1.0", login: "logged_in", failedToday: 0 },
      { runtime: "codex", kind: "codex", available: true, login: "logged_out", failedToday: 2 },
    ],
    runs: [
      { runId: "01JA0000000000000000000R01", memberId: ID.bot, state: "running", startedAt: T0 - 600_000, bootMs: 1250, cpuCores: 1.25, memBytes: 1395864371, scratchBytes: 734003200 },
      { runId: "01JA0000000000000000000R02", memberId: ID.bot, groupId: ID.general, topicId: ID.topic, state: "waiting", startedAt: T0 - 60_000 },
      { runId: "01JA0000000000000000000R03", state: "queued" },
    ],
    members: [{ memberId: ID.bot, running: 6, waiting: 2, queued: 1, cpuCores: 2.65, memBytes: 10307921510, tokensToday: 6800000, finishedToday: 48 }],
    lastFailure: { runId: "01JA0000000000000000000R09", memberId: ID.bot, at: T0 - 900_000, title: "对一下十月的账单" },
  };
  ok("http/machine-monitor.json", "MachineMonitor", { ...monitor, homes: monitorHomes(ID) });
  ok("http/machine-monitor-offline.json", "MachineMonitor", {
    machine: { id: R.machine, name: "laptop", connected: false },
    series: { range: "15m", from: T0 - 900_000, stepMs: 30_000, cpuPct: [], memPct: [], diskPct: [], netRxBps: [], netTxBps: [] },
    capacity: { slots: 0, running: 0, canTake: 0 },
    queue: { count: 0 },
    today: { finished: 0, succeeded: 0, failed: 0, finishedYesterday: 0, tokens: 0 },
    clis: [],
    runs: [],
    members: [],
  }, "never sent metrics");
  bad("http/machine-monitor-negative.json", "MachineMonitor", { ...monitor, queue: { count: -1 } }, "counts are not negative");

  // Sign in and API keys from the app (feature "accounts")
  ok("http/start-login-request.json", "StartLoginRequest", { runtime: "claude" });
  ok("http/login-code-request.json", "LoginCodeRequest", { code: "abc123#state456" });
  ok("http/machine-login.json", "MachineLogin", { loginId: "L01", runtime: "codex", state: "device_code", url: "https://auth.openai.com/codex/device", userCode: "ABCD-12345", updatedAt: T0 });
  ok("http/machine-login-done.json", "MachineLogin", { loginId: "L01", runtime: "claude", state: "done", account: { email: "owner@example.com", plan: "max" }, updatedAt: T0 });
  ok("http/machine-secrets.json", "MachineSecretsResponse", { publicKey: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=", secrets: [{ name: "OPENAI_API_KEY", last4: "x9Qz", members: [], updatedAt: T0 }] });
  ok("http/machine-secrets-old-daemon.json", "MachineSecretsResponse", { secrets: [] }, "the daemon cannot take keys");
  ok("http/set-secret-request.json", "SetSecretRequest", { sealed: "c2VhbGVkLWJveC1ieXRlcw==", members: [ID.bot] });

  // 活动记录 (team admin)
  ok("http/activity-response.json", "ActivityResponse", {
    entries: [
      { id: 42, at: T0, kind: "level", action: "member.update", actorId: ID.owner, target: ID.bot, details: { level: ["member", "owner"] } },
      { id: 41, at: T0 - 60_000, kind: "key", action: "machine.secret.set", actorId: ID.owner, target: R.machine, machineId: R.machine, details: { name: "OPENAI_API_KEY", members: [] } },
      { id: 40, at: T0 - 120_000, kind: "login", action: "email.sign_in", actorId: ID.alice, target: ID.alice },
    ],
    hasMore: true,
  });
  ok("http/activity-response-empty.json", "ActivityResponse", { entries: [], hasMore: false });
  ok("http/activity-response-server.json", "ActivityResponse", {
    entries: [
      { id: 47, at: T0 + 120_000, kind: "budget", action: "budget.raised", actorId: ID.owner, target: ID.bot, details: { extraCents: 5000, runId: "01JA0000000000000000000R10" } },
      { id: 46, at: T0 + 60_000, kind: "budget", action: "budget.paused", actorId: ID.bot, target: ID.bot, details: { runId: "01JA0000000000000000000R10", topicId: ID.topic, budgetCents: 10000, spentCents: 10040, title: "对一下十一月的账单" } },
      { id: 45, at: T0, kind: "budget", action: "budget.reached", actorId: ID.bot, target: ID.bot, details: { budgetCents: 10000, spentCents: 10040 } },
      { id: 44, at: T0 - 60_000, kind: "run", action: "run.failed", actorId: ID.bot, target: ID.topic, machineId: R.machine, details: { runId: "01JA0000000000000000000R09", groupId: ID.general, requestedBy: ID.owner, title: "对一下十月的账单" } },
      { id: 43, at: T0 - 120_000, kind: "machine", action: "machine.online", target: R.machine, machineId: R.machine, details: { offlineMs: 2_400_000 } },
    ],
    hasMore: false,
  });

  // 用量 (team admin)
  const spend = (c: number, runs: number) => ({ costUsd: c, inputTokens: runs * 90000, outputTokens: runs * 9000, runs, topics: runs - 1 });
  ok("http/team-usage.json", "TeamUsage", {
    from: T0 - 7 * 86_400_000,
    to: T0,
    total: { ...spend(212.5, 12), unpricedTokens: 198000 },
    previous: { costUsd: 180.25, topics: 9 },
    teamBudgetCents: 40000,
    bots: [{ memberId: ID.bot, ...spend(86.5, 5), budgetCents: 10000, heldRuns: 1, models: ["claude-opus-5-5", "claude-haiku-4-5"] }],
    initiators: [{ memberId: ID.owner, ...spend(74.5, 4) }],
    machines: [{ machineId: R.machine, ...spend(212.5, 12) }],
    pairs: [{ initiatorId: ID.owner, memberId: ID.bot, ...spend(52.5, 3) }],
    models: [
      { model: "claude-opus-5-5", name: "Claude Opus 5.5", runtimes: ["claude"], ...spend(190.5, 9) },
      { model: "gpt-5.1-codex", name: "GPT-5.1 Codex", runtimes: ["codex"], ...spend(12.5, 2), estimatedUsd: 12.5 },
    ],
    runtimes: [{ runtime: "claude", machineId: R.machine, ...spend(200.5, 10) }, { runtime: "codex", ...spend(12.5, 2), estimatedUsd: 12.5 }],
    daily: [{ start: T0 - 7 * 86_400_000, costUsd: 32.5, bots: [{ memberId: ID.bot, costUsd: 32.5 }] }],
  });

  // 成员 (team admin)
  ok("http/team-roster.json", "TeamRoster", {
    members: [
      { memberId: ID.owner, joinedAt: T0 - 30 * 86_400_000, lastSeenAt: T0, devices: [{ label: "Joye 的 MacBook Pro", createdAt: T0 - 30 * 86_400_000, lastUsedAt: T0 }] },
      { memberId: ID.alice, joinedAt: T0 - 20 * 86_400_000, addedBy: ID.owner, devices: [] },
    ],
    invites: [{ id: ID.msg, name: "Lina", kind: "human", level: "member", createdBy: ID.owner, createdAt: T0 - 3 * 86_400_000, expiresAt: T0 + 4 * 86_400_000 }],
  });

  // Front desk
  const decision = { messageId: ID.msg, topicId: ID.topic, authorId: ID.owner, action: "dispatch", reason: "needs the repo", confidence: 0.9, brief: { goal: "修好登录页的测试", doneWhen: ["cargo test 通过"] }, model: "deepseek-chat", ms: 1800, inputTokens: 900, outputTokens: 60, at: T0 };
  ok("entities/front-desk-decision.json", "FrontDeskDecision", decision);
  ok("http/front-desk-decisions-response.json", "FrontDeskDecisionsResponse", { decisions: [decision, { ...decision, action: "reply", reason: "a greeting", brief: undefined, reply: "你好", replyMessageId: ID.msg2 }] });
  ok("http/front-desk-decisions-response-fallback.json", "FrontDeskDecisionsResponse", { decisions: [{ ...decision, confidence: 0.5, reason: "", brief: undefined, fallback: "model error: 500 overloaded" }] }, "the model failed: the request became a run");
  bad("http/front-desk-decisions-response-bad-action.json", "FrontDeskDecisionsResponse", { decisions: [{ ...decision, action: "escalate" }] }, "unknown action");

  ok("http/bot-metrics.json", "BotMetrics", {
    since: T0,
    frontDesk: { decisions: 40, byAction: { reply: 14, dispatch: 22, ask: 3, skip: 1 }, fallbacks: 2, p50Ms: 1800, p95Ms: 4200, inputTokens: 36000, outputTokens: 2400 },
    runs: { total: 25, done: 21, failed: 1, blocked: 1, cancelled: 0, restarted: 2, continued: 1, interventions: 5, p50Ms: 420000, p95Ms: 1800000 },
  });
  bad("http/bot-metrics-negative.json", "BotMetrics", { since: T0, frontDesk: { decisions: -1 }, runs: {} }, "counts are not negative");

  // Models and effort (feature "effort")
  const codexCli = {
    runtime: "codex",
    kind: "codex",
    command: "codex",
    version: "codex-cli 0.159.0",
    available: true,
    models: [
      { id: "gpt-6-astra", name: "GPT-6-Astra", efforts: ["low", "medium", "high", "xhigh", "max"], defaultEffort: "low", isDefault: true },
      { id: "gpt-6-sol", name: "GPT-6-Sol", efforts: ["low", "medium", "high"], defaultEffort: "medium" },
    ],
    efforts: ["low", "medium", "high", "xhigh", "max"],
  };
  const claudeCli = { runtime: "claude", kind: "claude", command: "claude", available: true, models: [{ id: "fable" }, { id: "opus", isDefault: true }, { id: "sonnet" }, { id: "haiku" }], efforts: ["low", "medium", "high", "xhigh", "max"] };
  const antigravityCli = { runtime: "antigravity", kind: "antigravity", command: "agy", version: "1.5.12", available: true, models: [{ id: "gemini-4-neon-high", name: "Gemini 4 Neon (High)" }], gates: true, resume: true, aside: false };
  ok("entities/machine-models.json", "Machine", { ...machine, features: ["effort"], clis: [codexCli, claudeCli, antigravityCli] }, "CLIs report models and efforts");
  ok("http/set-bot-runner-request-effort.json", "SetBotRunnerRequest", { runtime: "claude", model: "opus", effort: "high" });
  ok("http/set-bot-runner-request-effort-clear.json", "SetBotRunnerRequest", { runtime: "claude", effort: null }, "null clears the effort");
  bad("http/set-bot-runner-request-bad-effort.json", "SetBotRunnerRequest", { runtime: "claude", effort: "" }, "effort is not empty");
  ok("http/bot-runner-effort.json", "BotRunner", { botId: ID.bot, runtime: "claude", labels: [], model: "opus", effort: "high", envAllowlist: [], enabled: true, updatedAt: T0 });
  // Gated actions (feature "gates")
  ok("entities/machine-gates.json", "Machine", { ...machine, features: ["effort", "gates"], clis: [codexCli, { ...claudeCli, gates: true }] }, "Claude Code runs stop at gated commands, Codex runs do not");
  const gated = { t: "run.assign", runId: "r1", botMemberId: ID.bot, groupId: ID.general, topicId: ID.topic, runtime: "claude", prompt: "合并 PR 12", envAllowlist: [], leaseMs: 600_000 };
  ok("machine/down-run.assign-gates.json", "MachineDownFrame", { ...gated, gates: [{ kind: "mergeMain", patterns: ["\\bgh pr merge\\b"] }, { kind: "deployProd", patterns: ["\\bfly(ctl)? deploy\\b", "\\bdeploy-prod\\.sh\\b"] }] }, "the team's active kinds with their patterns");
  ok("machine/run-event-approval.request-gate.json", "RunEvent", { type: "approval.request", approvalId: "daemon-gate-1", title: "合并到 main", detail: "gh pr merge 12 --squash", kind: "mergeMain", command: "gh pr merge 12 --squash" }, "the daemon stopped a gated command");
  ok("machine/down-run.approval-scope-run.json", "MachineDownFrame", { t: "run.approval", runId: "r1", approvalId: "daemon-gate-1", decision: "approve", scope: "run" }, "这件事里都同意");  ok("http/create-machine-request.json", "CreateMachineRequest", { name: "mac-mini", labels: ["mac", "main"] });
  bad("http/create-machine-request-bad-label.json", "CreateMachineRequest", { name: "mac-mini", labels: ["has space"] }, "label with a space");
  ok("http/create-machine-response.json", "CreateMachineResponse", { machine: offline, token: "tm_MMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMM" }, "token is a fake placeholder");
  ok("http/machines-response.json", "MachinesResponse", [machine, { ...offline, revoked: true }]);
}
