#!/usr/bin/env python3
"""Fake Antigravity CLI (`agy`): stream-json in/out, `agy models`, `--conversation` resume,
and `.agents/hooks.json` PreToolUse hooks.

Prompt keywords:
- "slow": streams 4 deltas 0.1s apart.
- "hang": writes fake.pid and sleeps until killed.
- "gated": reads `.agents/hooks.json` in cwd and runs PreToolUse for `gh pr merge 12 --squash` and
  `ls`, writing results to `gate-agy.json`.
- "hold": waits for the next stdin user message before replying to turn 1, so follow-up input
  queuing is exercised.
"""
import json, os, re, subprocess, sys, time

args = sys.argv[1:]
if args == ["--version"]:
    print("1.5.12")
    sys.exit(0)
if args == ["models"]:
    print("gemini-4-neon-high\tGemini 4 Neon (High)")
    print("claude-opus-5-5-medium\tClaude Opus 5.5 (Medium)")
    sys.exit(0)

assert "--input-format" in args and "stream-json" in args
assert "--output-format" in args and "stream-json" in args
assert "--dangerously-skip-permissions" in args

with open("argv.json", "w") as f:
    json.dump(args, f)

sid = args[args.index("--conversation") + 1] if "--conversation" in args else "agy-sess-1"
model = args[args.index("--model") + 1] if "--model" in args else "gemini-4-neon-high"

hooks = []
if os.path.isfile(".agents/hooks.json"):
    data = json.load(open(".agents/hooks.json"))
    for group in data.values():
        if isinstance(group, dict):
            hooks.extend(group.get("PreToolUse", []))


def run_pre_tool(name, tool_args):
    for g in hooks:
        matcher = g.get("matcher", "")
        if matcher and not re.fullmatch(matcher, name):
            continue
        for h in g.get("hooks", []):
            payload = {
                "hookEventName": "PreToolUse",
                "conversationId": sid,
                "cwd": os.getcwd(),
                "toolCall": {"id": "tc1", "name": name, "args": tool_args},
            }
            r = subprocess.run(
                h["command"],
                shell=True,
                input=json.dumps(payload),
                capture_output=True,
                text=True,
                timeout=h.get("timeout", 60),
            )
            if r.stdout.strip():
                dec = json.loads(r.stdout)
                if dec.get("decision") == "deny":
                    return dec.get("reason", "denied")
    return None


def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


emit({"event": "init", "conversation_id": sid, "init": {"cwd": os.getcwd(), "model": model, "tools": ["run_command"]}})

turn = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    if msg.get("event") != "user":
        continue
    turn += 1
    content = msg["message"]["content"]
    with open("prompts.jsonl", "a") as pf:
        pf.write(json.dumps({"n": turn, "text": content}) + "\n")

    if "hang" in content:
        open("fake.pid", "w").write(str(os.getpid()))
        while True:
            time.sleep(1)

    if "gated" in content:
        d1 = run_pre_tool("run_command", {"CommandLine": "gh pr merge 12 --squash"})
        d2 = run_pre_tool("run_command", {"CommandLine": "ls"})
        json.dump({"merge": d1, "ls": d2}, open("gate-agy.json", "w"))
        emit({
            "event": "step_update",
            "step_update": {
                "conversation_id": sid,
                "step_index": turn * 10 + 1,
                "state": "DONE",
                "step_type": "tool",
                "tool_name": "run_command",
                "tool_info": {"name": "run_command", "parameters": {"CommandLine": "gh pr merge 12 --squash"}, "error": {"message": d1} if d1 else None},
            },
        })

    if "slow" in content:
        for ch in ["pa", "rt ", "1", "!"]:
            emit({"event": "step_update", "step_update": {"conversation_id": sid, "step_index": turn * 10 + 2, "state": "ACTIVE", "step_type": "agent_response", "text_delta": ch}})
            time.sleep(0.05)
        emit({"event": "step_update", "step_update": {"conversation_id": sid, "step_index": turn * 10 + 2, "state": "DONE", "step_type": "agent_response"}})
        reply = "part 1!"
    else:
        reply = f"agy {turn}: {content}"
        emit({"event": "step_update", "step_update": {"conversation_id": sid, "step_index": turn * 10 + 2, "state": "DONE", "step_type": "agent_response", "text_delta": reply}})

    if "hold" in content and turn == 1:
        # Delay result slightly so daemon queues follow-up input during open turn.
        time.sleep(0.25)

    emit({
        "event": "result",
        "result": {
            "conversation_id": sid,
            "status": "SUCCESS",
            "response": reply,
            "num_turns": turn,
            "usage": {"input_tokens": 50 * turn, "output_tokens": 10 * turn, "cache_read_tokens": 200, "total_tokens": 60 * turn},
        },
    })

brain = os.path.join(os.environ.get("HOME", "/tmp"), ".gemini", "antigravity-cli", "brain", sid, ".system_generated", "logs")
os.makedirs(brain, exist_ok=True)
open(os.path.join(brain, "transcript.jsonl"), "a").write(json.dumps({"sid": sid}) + "\n")
