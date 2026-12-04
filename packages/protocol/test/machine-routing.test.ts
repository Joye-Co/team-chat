import { expect, test } from "bun:test";
import {
  BotRunner,
  CreateMachineRequest,
  Machine,
  MachineCapabilities,
  MachineInfo,
  SetBotRunnerRequest,
  UpdateMachineRequest,
} from "../src/index.ts";

test("MachineInfo and Machine capabilities enforce regex and max 16", () => {
  expect(MachineCapabilities.safeParse(["sudo", "docker", "a", "gpu_0.1-test"]).success).toBe(true);
  expect(MachineCapabilities.safeParse(["a".repeat(32)]).success).toBe(true);
  expect(MachineCapabilities.safeParse(["a".repeat(33)]).success).toBe(false);
  expect(MachineCapabilities.safeParse([""]).success).toBe(false);
  expect(MachineCapabilities.safeParse(["Sudo"]).success).toBe(false);
  expect(MachineCapabilities.safeParse(["_sudo"]).success).toBe(false);
  expect(MachineCapabilities.safeParse(["has space"]).success).toBe(false);
  expect(MachineCapabilities.safeParse(Array.from({ length: 16 }, (_, i) => `cap${i}`)).success).toBe(true);
  expect(MachineCapabilities.safeParse(Array.from({ length: 17 }, (_, i) => `cap${i}`)).success).toBe(false);

  const info = {
    name: "linux-1",
    labels: [],
    daemonVersion: "1.4.0",
    os: "linux",
    arch: "x86_64",
    maxParallelRuns: 4,
    capabilities: ["sudo", "docker"],
  };
  expect(MachineInfo.safeParse(info).success).toBe(true);
  expect(MachineInfo.safeParse({ ...info, capabilities: ["Bad"] }).success).toBe(false);

  const machine = {
    id: "M1",
    name: "linux-1",
    labels: [],
    createdBy: "U1",
    createdAt: 1,
    connected: true,
    healthy: true,
    runningRuns: [],
    note: "n".repeat(300),
    capabilities: ["sudo"],
  };
  expect(Machine.safeParse(machine).success).toBe(true);
  expect(Machine.safeParse({ ...machine, note: "n".repeat(301) }).success).toBe(false);
  expect(Machine.safeParse({ ...machine, capabilities: ["Bad"] }).success).toBe(false);
});

test("CreateMachineRequest and UpdateMachineRequest note handling", () => {
  expect(CreateMachineRequest.safeParse({ name: "m1", note: "" }).success).toBe(true);
  expect(CreateMachineRequest.safeParse({ name: "m1", note: "n".repeat(300) }).success).toBe(true);
  expect(CreateMachineRequest.safeParse({ name: "m1", note: "n".repeat(301) }).success).toBe(false);

  expect(UpdateMachineRequest.safeParse({ note: "hello" }).success).toBe(true);
  expect(UpdateMachineRequest.safeParse({ note: null }).success).toBe(true);
  expect(UpdateMachineRequest.safeParse({}).success).toBe(false);
});

test("SetBotRunnerRequest and BotRunner machineIds", () => {
  expect(SetBotRunnerRequest.safeParse({ runtime: "claude" }).success).toBe(true);
  expect(SetBotRunnerRequest.safeParse({ runtime: "claude", machineIds: null }).success).toBe(true);
  expect(SetBotRunnerRequest.safeParse({ runtime: "claude", machineIds: [] }).success).toBe(true);
  expect(SetBotRunnerRequest.safeParse({ runtime: "claude", machineIds: Array.from({ length: 32 }, (_, i) => `M${i}`) }).success).toBe(true);
  expect(SetBotRunnerRequest.safeParse({ runtime: "claude", machineIds: Array.from({ length: 33 }, (_, i) => `M${i}`) }).success).toBe(false);
  expect(
    BotRunner.safeParse({
      botId: "B1",
      runtime: "claude",
      labels: [],
      envAllowlist: [],
      enabled: true,
      updatedAt: 1,
      machineIds: ["M1", "M2"],
    }).success,
  ).toBe(true);
});
