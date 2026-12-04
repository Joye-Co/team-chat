import { env, runDurableObjectAlarm } from "cloudflare:test";
import { BotRunner, Machine } from "@chat/protocol";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DECIDE_TOOL, settle, systemPrompt } from "../src/agent/frontdesk";
import {
  type DispatchCtx,
  type MachineView,
  candidates,
  formatMachinesForRouter,
  matchTarget,
  mayTake,
  normalizeOs,
  personalBlock,
  placesFor,
  toMachine,
} from "../src/bots/dispatch";
import { Daemon, HEALTH } from "./daemon";
import { Client, api, clientMsgId, createGroup, createMember, waitUntil } from "./helpers";

afterEach(() => {
  vi.restoreAllMocks();
});

const realFetch = globalThis.fetch;

function fakeDesk(decisions: (unknown | Error)[]): { body: any }[] {
  const seen: { body: any }[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input: RequestInfo | URL, init?: RequestInit) => {
    const req = new Request(input, init);
    if (!/api\.deepseek\.com/.test(req.url)) return realFetch(input as RequestInfo, init);
    const body = (await req.json()) as any;
    if (!body.tools) return Response.json({ choices: [{ message: { role: "assistant", content: "标题" } }] });
    if (body.tool_choice?.function?.name !== "decide") return Response.json({ choices: [{ message: { role: "assistant", content: '{"lessons":[]}' } }] });
    seen.push({ body });
    const d = decisions.shift();
    if (d instanceof Error) return new Response(JSON.stringify({ error: { message: d.message } }), { status: 500 });
    return Response.json({
      choices: [{ message: { role: "assistant", content: null, tool_calls: [{ type: "function", function: { name: "decide", arguments: JSON.stringify(d) } }] } }],
      usage: { prompt_tokens: 900, completion_tokens: 60 },
    });
  });
  return seen;
}

async function aiOn(token: string): Promise<void> {
  const r = await api("/v1/settings/ai", { method: "PUT", token, body: { provider: "deepseek", model: "deepseek-chat", apiKey: "sk-test-router" } });
  expect(r.status, JSON.stringify(r.body)).toBe(200);
}

describe("migration 0022_machine_routing", () => {
  it("adds machines.note and bot_runners.machine_ids columns", async () => {
    const mCols = await env.DB.prepare("PRAGMA table_info(machines)").all<{ name: string }>();
    const rCols = await env.DB.prepare("PRAGMA table_info(bot_runners)").all<{ name: string }>();
    expect(mCols.results.map((c) => c.name)).toContain("note");
    expect(rCols.results.map((c) => c.name)).toContain("machine_ids");
  });
});

describe("machine notes, capabilities, and runner machineIds HTTP routes", () => {
  it("creates, updates, preserves, and clears machine notes, and surfaces capabilities respecting visibility", async () => {
    const admin = await createMember({ level: "owner", name: "Joye" });
    const alice = await createMember({ name: "Alice" });

    const created = await api("/v1/machines", {
      token: admin.token,
      body: { name: "linux-1", labels: ["linux"], note: "Build & Docker host" },
    });
    expect(created.status, JSON.stringify(created.body)).toBe(200);
    expect(Machine.parse(created.body.machine).note).toBe("Build & Docker host");

    const aliceCreated = await api("/v1/machines", {
      token: alice.token,
      body: { name: "alice-linux", personal: true, note: "Alice private host" },
    });
    expect(aliceCreated.status).toBe(200);

    // Connect daemon with capabilities + runsIn.
    const { d: teamDaemon } = await Daemon.connect(created.body.token, {
      name: "linux-1",
      os: "linux",
      runsIn: "host",
      capabilities: ["sudo", "docker"],
    });
    const { d: aliceDaemon } = await Daemon.connect(aliceCreated.body.token, {
      name: "alice-linux",
      os: "linux",
      runsIn: "host",
      capabilities: ["sudo"],
    });

    // Admin sees full team machine with note + capabilities, and cut-down Alice machine without them.
    const adminList = await api("/v1/machines", { token: admin.token });
    expect(adminList.status).toBe(200);
    const adminTeam = Machine.parse(adminList.body.find((x: any) => x.id === created.body.machine.id));
    expect(adminTeam.note).toBe("Build & Docker host");
    expect(adminTeam.capabilities).toEqual(["sudo", "docker"]);
    const adminSeesAlice = Machine.parse(adminList.body.find((x: any) => x.id === aliceCreated.body.machine.id));
    expect(adminSeesAlice.note).toBeUndefined();
    expect(adminSeesAlice.capabilities).toBeUndefined();

    // Alice sees her own personal machine in full, and cut-down team machine without note/capabilities.
    const aliceList = await api("/v1/machines", { token: alice.token });
    expect(aliceList.status).toBe(200);
    const aliceOwn = Machine.parse(aliceList.body.find((x: any) => x.id === aliceCreated.body.machine.id));
    expect(aliceOwn.note).toBe("Alice private host");
    expect(aliceOwn.capabilities).toEqual(["sudo"]);
    const aliceSeesTeam = Machine.parse(aliceList.body.find((x: any) => x.id === created.body.machine.id));
    expect(aliceSeesTeam.note).toBeUndefined();
    expect(aliceSeesTeam.capabilities).toBeUndefined();

    // PATCH with name only keeps note; PATCH with note updates it; PATCH with note: null clears it.
    const renamed = await api(`/v1/machines/${created.body.machine.id}`, {
      method: "PATCH",
      token: admin.token,
      body: { name: "linux-prod" },
    });
    expect(renamed.status).toBe(200);
    expect(renamed.body.note).toBe("Build & Docker host");

    const updated = await api(`/v1/machines/${created.body.machine.id}`, {
      method: "PATCH",
      token: admin.token,
      body: { note: "Updated note" },
    });
    expect(updated.status).toBe(200);
    expect(updated.body.note).toBe("Updated note");

    const cleared = await api(`/v1/machines/${created.body.machine.id}`, {
      method: "PATCH",
      token: admin.token,
      body: { note: null },
    });
    expect(cleared.status).toBe(200);
    expect(cleared.body.note).toBeUndefined();

    // Note > 300 chars rejected at boundary.
    expect((await api("/v1/machines", { token: admin.token, body: { name: "x", note: "a".repeat(301) } })).status).toBe(400);
    expect((await api(`/v1/machines/${created.body.machine.id}`, { method: "PATCH", token: admin.token, body: { note: "a".repeat(301) } })).status).toBe(400);

    // Audit details capture create note and update/clear note.
    const createAudit = await env.DB.prepare("SELECT details FROM audit WHERE action = 'machine.create' AND target = ?")
      .bind(created.body.machine.id)
      .first<{ details: string }>();
    expect(JSON.parse(createAudit!.details).note).toBe("Build & Docker host");
    const updateAudits = await env.DB.prepare("SELECT details FROM audit WHERE action = 'machine.update' AND target = ? ORDER BY id")
      .bind(created.body.machine.id)
      .all<{ details: string }>();
    expect(updateAudits.results.map((r) => JSON.parse(r.details))).toEqual([
      { name: "linux-prod" },
      { note: "Updated note" },
      { note: null },
    ]);

    teamDaemon.close();
    aliceDaemon.close();
  });

  it("validates, deduplicates, updates, clears machineIds on bot_runners, and unpins on personal ownership transfer", async () => {
    const admin = await createMember({ level: "owner", name: "Admin1" });
    const admin2 = await createMember({ level: "owner", name: "Admin2" });
    const alice = await createMember({ name: "Alice" });
    const bot = await createMember({ kind: "bot", name: "dev" });
    const bot2 = await createMember({ kind: "bot", name: "ops" });

    const m1 = (await api("/v1/machines", { token: admin.token, body: { name: "m1" } })).body.machine.id as string;
    const m2 = (await api("/v1/machines", { token: admin.token, body: { name: "m2" } })).body.machine.id as string;
    const m3 = (await api("/v1/machines", { token: admin.token, body: { name: "m3" } })).body.machine.id as string;
    const aliceMac = (await api("/v1/machines", { token: alice.token, body: { name: "alice-mac" } })).body.machine.id as string;

    // Legacy single machineId first.
    const pin = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin.token,
      body: { runtime: "codex", machineId: m1 },
    });
    expect(pin.status).toBe(200);
    expect(BotRunner.parse(pin.body).machineId).toBe(m1);

    // Unknown / revoked machine in machineIds -> 404.
    expect(
      (await api(`/v1/bots/${bot.id}/runner`, { method: "PUT", token: admin.token, body: { runtime: "codex", machineIds: [m1, "01UNKNOWN00000000000000000"] } })).status,
    ).toBe(404);
    // Personal machine of another user in machineIds -> 403 machine.not_yours.
    const forbidden = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin.token,
      body: { runtime: "codex", machineIds: [m1, aliceMac] },
    });
    expect(forbidden.status).toBe(403);
    expect(forbidden.body.error?.reason).toBe("machine.not_yours");

    // Non-empty machineIds deduplicates AND clears legacy machine_id when machineId is omitted.
    const pool = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin.token,
      body: { runtime: "codex", machineIds: [m1, m2, m1] },
    });
    expect(pool.status, JSON.stringify(pool.body)).toBe(200);
    expect(BotRunner.parse(pool.body)).toMatchObject({ machineIds: [m1, m2] });
    expect(pool.body.machineId).toBeUndefined();

    // Updating another field with machineIds undefined preserves machine_ids.
    const kept = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin.token,
      body: { runtime: "claude" },
    });
    expect(kept.status).toBe(200);
    expect(kept.body.machineIds).toEqual([m1, m2]);

    // admin2 places bot2 on [m1] (so updated_by = admin2).
    const bot2Pool = await api(`/v1/bots/${bot2.id}/runner`, {
      method: "PUT",
      token: admin2.token,
      body: { runtime: "codex", machineIds: [m1] },
    });
    expect(bot2Pool.status).toBe(200);

    // admin2 claims m1 as personal ("me"): admin's bot loses m1 from machineIds (keeping [m2]) and
    // gets checked in personalBots, while admin2's own bot2 keeps [m1].
    const claim = await api(`/v1/machines/${m1}`, { method: "PATCH", token: admin2.token, body: { owner: "me" } });
    expect(claim.status, JSON.stringify(claim.body)).toBe(200);
    expect(claim.body.ownerId).toBe(admin2.id);
    expect(claim.body.personalBots).toEqual([{ botId: bot.id }]);

    const botAfterClaim = await api(`/v1/bots/${bot.id}/runner`, { token: admin2.token });
    expect(botAfterClaim.body.machineIds).toEqual([m2]);
    const bot2AfterClaim = await api(`/v1/bots/${bot2.id}/runner`, { token: admin2.token });
    expect(bot2AfterClaim.body.machineIds).toEqual([m1]);

    // Revoking m3 also removes m3 from machineIds.
    const withM3 = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin2.token,
      body: { runtime: "claude", machineIds: [m2, m3] },
    });
    expect(withM3.status).toBe(200);
    expect((await api(`/v1/machines/${m3}`, { method: "DELETE", token: admin2.token })).status).toBe(200);
    expect((await api(`/v1/bots/${bot.id}/runner`, { token: admin2.token })).body.machineIds).toEqual([m2]);

    // Empty array or null clears machineIds.
    const clearedEmpty = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin2.token,
      body: { runtime: "claude", machineIds: [] },
    });
    expect(clearedEmpty.status).toBe(200);
    expect(clearedEmpty.body.machineIds).toBeUndefined();

    await api(`/v1/bots/${bot.id}/runner`, { method: "PUT", token: admin2.token, body: { runtime: "claude", machineIds: [m2] } });
    const clearedNull = await api(`/v1/bots/${bot.id}/runner`, {
      method: "PUT",
      token: admin2.token,
      body: { runtime: "claude", machineIds: null },
    });
    expect(clearedNull.status).toBe(200);
    expect(clearedNull.body.machineIds).toBeUndefined();
  });
});

describe("dispatch pool, ownership isolation, and target helpers", () => {
  const now = Date.UTC(2026, 11, 1, 12, 0);
  const mv = (id: string, more: Partial<MachineView> = {}): MachineView => ({
    id,
    name: id,
    labels: ["default"],
    revoked: false,
    connected: true,
    lastHeartbeatAt: now - 1000,
    info: { name: id, labels: [], daemonVersion: "1.4.0", os: "linux", arch: "x86_64", maxParallelRuns: 2, runsIn: "host" },
    health: HEALTH,
    clis: [{ runtime: "claude", kind: "claude", command: "claude", available: true }],
    runningRuns: [],
    ...more,
  });

  it("enforces machineIds pool and never lets pool bypass personal ownership", () => {
    const teamA = mv("team-a");
    const teamB = mv("team-b");
    const aliceOwn = mv("alice-own", { ownerId: "alice", personalBots: new Map() });
    const runner = { runtime: "claude", labels: [], machineIds: ["team-a", "alice-own"] };

    const ctxBob: DispatchCtx = { botId: "bot", requestedFor: "bob" };
    const ctxAlice: DispatchCtx = { botId: "bot", requestedFor: "alice" };
    const ctxHookByAlice: DispatchCtx = { botId: "bot", requestedFor: null, updatedBy: "alice" };
    const ctxHookByAdmin: DispatchCtx = { botId: "bot", requestedFor: null, updatedBy: "admin" };

    expect(mayTake(teamA, runner, ctxBob)).toBe(true);
    expect(mayTake(teamB, runner, ctxBob)).toBe(false);
    // Pool includes alice-own, but Bob CANNOT use Alice's personal machine!
    expect(mayTake(aliceOwn, runner, ctxBob)).toBe(false);
    expect(candidates([teamA, teamB, aliceOwn], runner, now, [], ctxBob).map((x) => x.id)).toEqual(["team-a"]);
    // Alice can use both team-a and her own alice-own.
    expect(candidates([teamA, teamB, aliceOwn], runner, now, [], ctxAlice).map((x) => x.id)).toEqual(["alice-own", "team-a"]);
    // Hook run only uses personal machine if updatedBy === ownerId.
    expect(mayTake(aliceOwn, runner, ctxHookByAlice)).toBe(true);
    expect(mayTake(aliceOwn, runner, ctxHookByAdmin)).toBe(false);
    // personalBlock detects when pool only contains someone else's personal machine.
    expect(personalBlock([aliceOwn], { runtime: "claude", labels: [], machineIds: ["alice-own"] }, ctxBob)).toBe("alice");
    expect(placesFor([teamA, aliceOwn], runner, ctxBob).machines.map((x) => x.id)).toEqual(["team-a"]);
  });

  it("matches targets with normalized OS and capabilities, and formats router summary", () => {
    expect(normalizeOs("darwin")).toBe("macos");
    expect(normalizeOs("MacOS")).toBe("macos");
    expect(normalizeOs("LINUX")).toBe("linux");
    expect(normalizeOs("win32")).toBe("windows");
    expect(normalizeOs("freebsd")).toBeUndefined();

    const linux = mv("m-linux", {
      name: "prod-linux",
      capabilities: ["sudo", "docker"],
      note: "Ubuntu\nhost",
      info: { name: "prod-linux", labels: [], daemonVersion: "1.4.0", os: "linux", arch: "x86_64", maxParallelRuns: 4, runsIn: "host", capabilities: ["sudo", "docker"] },
    });
    const mac = mv("m-mac", {
      name: "mac-mini",
      info: { name: "mac-mini", labels: [], daemonVersion: "1.4.0", os: "darwin", arch: "arm64", maxParallelRuns: 2, runsIn: "host" },
    });

    expect(matchTarget(linux, { os: "linux", capabilities: ["docker"] })).toBe(true);
    expect(matchTarget(linux, { os: "linux", capabilities: ["docker", "gpu"] })).toBe(false);
    expect(matchTarget(mac, { os: "macos" })).toBe(true);
    expect(matchTarget(mac, { os: "linux" })).toBe(false);
    expect(matchTarget(linux, { machineId: "m-mac" })).toBe(false);
    expect(matchTarget(linux, { machineId: "m-linux" })).toBe(true);

    const summary = formatMachinesForRouter([linux, mac], now, "m-mac");
    expect(summary).toContain('id=m-linux name="prod-linux" os=linux runsIn=host capabilities=[sudo,docker] status=online(0/4) note="Ubuntu host"');
    expect(summary).toContain('id=m-mac name="mac-mini" os=macos runsIn=host status=online(0/2) lastSession=true');
    expect(toMachine(linux, "u1", 1, now)).toMatchObject({ note: "Ubuntu\nhost", capabilities: ["sudo", "docker"] });
  });
});

describe("FrontDesk Router and BotDesk target execution", () => {
  it("validates Decision.target bounds in DECIDE_TOOL and settle()", () => {
    const props = (DECIDE_TOOL.schema as any).properties;
    expect(props.target.properties.mode.enum).toEqual(["must", "prefer"]);
    expect(props.target.properties.os.enum).toEqual(["macos", "linux", "windows"]);
    expect(systemPrompt({ botName: "dev" })).toContain('mode: "must"');

    expect(
      settle({
        action: "dispatch",
        reason: "needs docker",
        confidence: 0.9,
        brief: { goal: "Run docker build" },
        target: { os: "linux", capabilities: ["docker"], mode: "must", reason: "requires docker" },
      }).decision.target,
    ).toEqual({ os: "linux", capabilities: ["docker"], mode: "must", reason: "requires docker" });

    expect(settle({ action: "dispatch", reason: "x", confidence: 0.9, target: { os: "solaris" } }).fallback).toBe("invalid decision");
    expect(settle({ action: "dispatch", reason: "x", confidence: 0.9, target: { mode: "always" } }).fallback).toBe("invalid decision");
    expect(settle({ action: "dispatch", reason: "x", confidence: 0.9, target: { capabilities: ["Invalid Cap"] } }).fallback).toBe("invalid decision");
    expect(
      settle({ action: "dispatch", reason: "x", confidence: 0.9, target: { capabilities: Array.from({ length: 17 }, (_, i) => `c${i}`) } }).fallback,
    ).toBe("invalid decision");
  });

  it("passes reachable machines to FrontDesk (filtered by ownership), handles must queuing vs prefer fallback, overrides lastSession, and ignores invalid targets", async () => {
    const owner = await createMember({ level: "owner", name: "Joye" });
    const alice = await createMember({ name: "Alice" });
    const bob = await createMember({ name: "Bob" });
    const bot = await createMember({ kind: "bot", name: "dev" });
    const gid = await createGroup(owner, [alice.id, bob.id, bot.id]);
    await aiOn(owner.token);

    const macRes = await api("/v1/machines", { token: owner.token, body: { name: "mac-box", note: "Xcode builds" } });
    const linuxRes = await api("/v1/machines", { token: owner.token, body: { name: "linux-box", note: "Docker & root ops" } });
    const aliceRes = await api("/v1/machines", { token: alice.token, body: { name: "alice-secret-mac", personal: true, note: "Alice private" } });
    const macId = macRes.body.machine.id as string;
    const linuxId = linuxRes.body.machine.id as string;
    const aliceId = aliceRes.body.machine.id as string;

    // Put bot on team pool [macId, linuxId], and Alice checks bot on her personal machine.
    expect(
      (await api(`/v1/bots/${bot.id}/runner`, { method: "PUT", token: owner.token, body: { runtime: "claude", machineIds: [macId, linuxId] } })).status,
    ).toBe(200);
    expect((await api(`/v1/machines/${aliceId}/bots/${bot.id}`, { method: "PUT", token: alice.token, body: {} })).status).toBe(200);

    const { d: macDaemon } = await Daemon.connect(macRes.body.token, {
      name: "mac-box",
      os: "macos",
      runtime: "claude",
      runsIn: "host",
      maxParallelRuns: 2,
      features: ["resume"],
      cli: { kind: "claude", resume: true },
    });
    const { d: linuxDaemon } = await Daemon.connect(linuxRes.body.token, {
      name: "linux-box",
      os: "linux",
      runtime: "claude",
      runsIn: "host",
      capabilities: ["sudo", "docker"],
      maxParallelRuns: 1,
      features: ["resume"],
      cli: { kind: "claude", resume: true },
    });
    const { d: aliceDaemon } = await Daemon.connect(aliceRes.body.token, {
      name: "alice-secret-mac",
      os: "macos",
      runtime: "claude",
      runsIn: "host",
    });

    const seen = fakeDesk([
      // 1. Bob starts a topic -> prefer macOS -> lands on mac-box and creates session s-mac.
      {
        action: "dispatch",
        reason: "mac build",
        confidence: 0.9,
        brief: { goal: "Run on mac" },
        target: { machineId: macId, mode: "prefer", reason: "macOS build" },
      },
      // 2. Bob follows up in same topic asking for Linux/Docker -> overrides lastSession (mac-box) -> lands on linux-box without resumeSessionId!
      {
        action: "dispatch",
        reason: "docker deploy on linux",
        confidence: 0.9,
        brief: { goal: "Run docker on linux" },
        target: { os: "linux", capabilities: ["docker"], mode: "must", reason: "needs docker" },
      },
      // 3. While linux-box is BUSY (maxParallelRuns: 1), Bob starts another topic with mode: "must" linux -> MUST queue, NOT fall back to mac-box!
      {
        action: "dispatch",
        reason: "must linux",
        confidence: 0.9,
        brief: { goal: "Sudo op on linux" },
        target: { os: "linux", capabilities: ["sudo"], mode: "must" },
      },
      // 4. While linux-box is STILL BUSY, Bob starts a topic with mode: "prefer" linux -> falls back to mac-box!
      {
        action: "dispatch",
        reason: "prefer linux",
        confidence: 0.9,
        brief: { goal: "Prefer linux but mac ok" },
        target: { os: "linux", mode: "prefer" },
      },
      // 5. Bob's request gets a hallucinated/unauthorized target (aliceId, mode: "must") -> ignored safely, lands on mac-box!
      {
        action: "dispatch",
        reason: "try alice machine",
        confidence: 0.9,
        brief: { goal: "Safe fallback" },
        target: { machineId: aliceId, mode: "must" },
      },
    ]);

    const { c: bobClient } = await Client.connect(bob.token);

    // 1. Topic 1: Bob's request on mac-box; FrontDesk prompt sees mac-box & linux-box, NEVER alice-secret-mac!
    const t1 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev build mac app", mentions: [bot.id] })).message.topicId as string;
    const assign1 = await macDaemon.next((f) => f.t === "run.assign" && f.topicId === t1);
    expect(seen[0].body.messages[1].content).toContain("Available computers for this member:");
    expect(seen[0].body.messages[1].content).toContain(macId);
    expect(seen[0].body.messages[1].content).toContain(linuxId);
    expect(seen[0].body.messages[1].content).not.toContain(aliceId);
    expect(seen[0].body.messages[1].content).not.toContain("alice-secret-mac");

    macDaemon.send({ t: "run.accept", runId: assign1.runId });
    macDaemon.event(assign1.runId, { type: "session", sessionId: "s-mac", runtime: "claude" });
    await macDaemon.acked(assign1.runId, macDaemon.done(assign1.runId, { status: "succeeded", resultText: "mac done", sessionId: "s-mac" }));
    await bobClient.waitEvent((e) => e.type === "run.updated" && e.data.run.id === assign1.runId && e.data.run.status === "done");

    // 2. Same topic: FrontDesk sees lastSession=true on mac-box, picks linux-box -> overrides lastSession!
    await bobClient.ok({ t: "send", groupId: gid, topicId: t1, clientMsgId: clientMsgId(), body: "@dev now build docker image on linux", mentions: [bot.id] });
    const assign2 = await linuxDaemon.next((f) => f.t === "run.assign" && f.topicId === t1);
    expect(seen[1].body.messages[1].content).toContain(`id=${macId}`);
    expect(seen[1].body.messages[1].content).toContain("lastSession=true");
    // Switched machine -> must NOT send mac-box's resumeSessionId!
    expect(assign2.resumeSessionId).toBeUndefined();
    linuxDaemon.send({ t: "run.accept", runId: assign2.runId });
    await bobClient.waitEvent((e) => e.type === "run.updated" && e.data.run.id === assign2.runId && e.data.run.status === "running");

    // 3. While linux-box is busy (1/1), mode: "must" queues instead of falling back to free mac-box.
    const t3 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev restart systemd service on linux", mentions: [bot.id] })).message.topicId as string;
    const queued3 = (await bobClient.waitEvent((e) => e.type === "run.updated" && e.data.run.topicId === t3 && e.data.run.queuedAt !== undefined)).data.run;
    expect(queued3.waitingFor).toBe("queue");
    expect(macDaemon.frames.some((f) => f.t === "run.assign" && f.topicId === t3)).toBe(false);

    // 4. While linux-box is busy, mode: "prefer" falls back immediately to mac-box.
    const t4 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev quick script, prefer linux", mentions: [bot.id] })).message.topicId as string;
    const assign4 = await macDaemon.next((f) => f.t === "run.assign" && f.topicId === t4);
    macDaemon.send({ t: "run.accept", runId: assign4.runId });
    await macDaemon.acked(assign4.runId, macDaemon.done(assign4.runId, { status: "succeeded", resultText: "ok" }));

    // 5. Unauthorized personal machine target (aliceId) is ignored safely and falls back to mac-box (never touches aliceDaemon).
    const t5 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev run something", mentions: [bot.id] })).message.topicId as string;
    const assign5 = await macDaemon.next((f) => f.t === "run.assign" && f.topicId === t5);
    macDaemon.send({ t: "run.accept", runId: assign5.runId });
    await macDaemon.acked(assign5.runId, macDaemon.done(assign5.runId, { status: "succeeded", resultText: "ok" }));
    expect(aliceDaemon.frames.filter((f) => f.t === "run.assign")).toEqual([]);

    // Finish assign2 on linux-box -> queued run 3 dispatches onto linux-box (honoring persisted target in RunRequest)!
    await linuxDaemon.acked(assign2.runId, linuxDaemon.done(assign2.runId, { status: "succeeded", resultText: "linux done" }));
    const assign3 = await linuxDaemon.next((f) => f.t === "run.assign" && f.runId === queued3.id);
    expect(assign3.topicId).toBe(t3);
    linuxDaemon.send({ t: "run.accept", runId: assign3.runId });
    await linuxDaemon.acked(assign3.runId, linuxDaemon.done(assign3.runId, { status: "succeeded", resultText: "done" }));
    await waitUntil(() => bobClient.events().some((e) => e.type === "run.updated" && e.data.run.id === assign3.runId && e.data.run.status === "done"), 5000, "run 3 done");

    macDaemon.close();
    linuxDaemon.close();
    aliceDaemon.close();
    bobClient.close();
  });

  it("queues mode=must on offline target rather than falling back, then dispatches when online; ignores hallucinated machineId", async () => {
    const owner = await createMember({ level: "owner", name: "Joye" });
    const bob = await createMember({ name: "Bob" });
    const bot = await createMember({ kind: "bot", name: "dev" });
    const gid = await createGroup(owner, [bob.id, bot.id]);
    await aiOn(owner.token);

    const macRes = await api("/v1/machines", { token: owner.token, body: { name: "mac-box", note: "macOS runner" } });
    const linuxRes = await api("/v1/machines", { token: owner.token, body: { name: "linux-box", note: "Linux host" } });
    const macId = macRes.body.machine.id as string;
    const linuxId = linuxRes.body.machine.id as string;

    expect(
      (await api(`/v1/bots/${bot.id}/runner`, { method: "PUT", token: owner.token, body: { runtime: "claude", machineIds: [macId, linuxId] } })).status,
    ).toBe(200);

    // Connect linux-box briefly so its OS/runtime are known, then close it so it goes offline.
    const { d: tmpLinux } = await Daemon.connect(linuxRes.body.token, {
      name: "linux-box",
      os: "linux",
      runtime: "claude",
      capabilities: ["docker"],
      cli: { kind: "claude" },
    });
    tmpLinux.close();
    await waitUntil(async () => {
      const list = await api("/v1/machines", { token: owner.token });
      return list.body.find((x: any) => x.id === linuxId)?.connected === false;
    }, 5000, "linux-box offline");

    const { d: macDaemon } = await Daemon.connect(macRes.body.token, {
      name: "mac-box",
      os: "macos",
      runtime: "claude",
      cli: { kind: "claude" },
    });

    fakeDesk([
      { action: "dispatch", reason: "must linux offline", confidence: 0.9, brief: { goal: "Run on linux" }, target: { machineId: linuxId, mode: "must" } },
      { action: "dispatch", reason: "hallucinated id", confidence: 0.9, brief: { goal: "Run anywhere" }, target: { machineId: "01HALLUCINATED000000000000", mode: "must" } },
    ]);

    const { c: bobClient } = await Client.connect(bob.token);

    // 1. Hallucinated ID vs offline must: first test offline must.
    const t1 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev run on linux", mentions: [bot.id] })).message.topicId as string;
    const offlineWait = (await bobClient.waitEvent((e) => e.type === "run.updated" && e.data.run.topicId === t1 && e.data.run.waitingFor === "offline")).data.run;
    expect(offlineWait.phase).toBe("waiting_computer");
    expect(macDaemon.frames.some((f) => f.t === "run.assign" && f.topicId === t1)).toBe(false);

    // 2. Hallucinated machineId -> ignored safely and runs on online mac-box.
    const t2 = (await bobClient.ok({ t: "send", groupId: gid, clientMsgId: clientMsgId(), body: "@dev run task 2", mentions: [bot.id] })).message.topicId as string;
    const assign2 = await macDaemon.next((f) => f.t === "run.assign" && f.topicId === t2);
    macDaemon.send({ t: "run.accept", runId: assign2.runId });
    await macDaemon.acked(assign2.runId, macDaemon.done(assign2.runId, { status: "succeeded", resultText: "ok" }));

    // 3. Reconnect linux-box -> alarm runs dispatchQueued and dispatches queued run 1 onto linux-box.
    const { d: linuxDaemon } = await Daemon.connect(linuxRes.body.token, {
      name: "linux-box",
      os: "linux",
      runtime: "claude",
      capabilities: ["docker"],
      cli: { kind: "claude" },
    });
    const benv = env as unknown as { BOT_DESK: DurableObjectNamespace };
    await runDurableObjectAlarm(benv.BOT_DESK.get(benv.BOT_DESK.idFromName(bot.id)));
    const assign1 = await linuxDaemon.next((f) => f.t === "run.assign" && f.runId === offlineWait.id);
    expect(assign1.topicId).toBe(t1);
    linuxDaemon.send({ t: "run.accept", runId: assign1.runId });
    await linuxDaemon.acked(assign1.runId, linuxDaemon.done(assign1.runId, { status: "succeeded", resultText: "ok" }));

    macDaemon.close();
    linuxDaemon.close();
    bobClient.close();
  });
});
