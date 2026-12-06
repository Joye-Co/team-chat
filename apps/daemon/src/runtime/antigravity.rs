//! Antigravity CLI (`agy`) headless: `agy --input-format stream-json --output-format stream-json
//! --dangerously-skip-permissions --disable-slash-commands`.
//!
//! Flow: stdin receives `{"event":"user","message":{"content":"..."}}` per turn; stdout emits
//! `init` once, `step_update` events during each turn, and `result` at the end of each turn.
//! Closing stdin ends the session cleanly.
//!
//! Resume (`resumeSessionId`): when `~/.gemini/antigravity-cli/brain/<id>` exists, `agy` starts
//! with `--conversation <id>`; otherwise a new session starts (with `fullPrompt` when available).
//!
//! Gated actions: `.agents/hooks.json` in `spec.cwd` installs a `PreToolUse` hook running
//! `chat-run gate` and is restored (along with `.git/info/exclude`) when the run ends.

use super::*;
use crate::proto::{FileChange, ModelUsage, RunEvent, Usage, truncate};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet, VecDeque};

pub struct AntigravityRuntime;

/// The start of a run's error when the CLI exited before its turn ended; the stderr tail follows.
pub const EXITED_EARLY: &str = "antigravity exited before the turn ended: ";

#[derive(Default)]
pub struct AntigravityNormalizer {
    pub session_id: Option<String>,
    pub runtime_name: String,
    pub model: Option<String>,
    pub last_result: Option<String>,
    pub last_is_error: bool,
    pub usage: Option<Usage>,
    pub failure: Option<crate::proto::RunFailure>,
    turn_n: u32,
    open: Option<String>,
    msg_text: BTreeMap<u64, String>,
    msg_emitted: bool,
    tools_started: HashSet<u64>,
    plan: PlanTracker,
}

impl AntigravityNormalizer {
    pub fn new(runtime_name: String, model: Option<String>) -> Self {
        Self {
            runtime_name,
            model,
            ..Self::default()
        }
    }

    pub fn queue_turn(&mut self) -> Vec<RunEvent> {
        self.turn_n += 1;
        let id = format!("t{}", self.turn_n);
        self.open = Some(id.clone());
        self.msg_text.clear();
        self.msg_emitted = false;
        self.tools_started.clear();
        vec![RunEvent::TurnStarted { turn_id: id }]
    }

    pub fn open_turns(&self) -> usize {
        usize::from(self.open.is_some())
    }

    fn turn(&self) -> Option<String> {
        self.open.clone()
    }

    pub fn failure_of(&self, error: Option<&str>) -> Option<crate::proto::RunFailure> {
        let typed = self.failure.clone().filter(|_| self.last_is_error);
        let words = |e: &str| match e.strip_prefix(EXITED_EARLY) {
            Some(tail) => crate::failure::from_stderr(tail),
            None => crate::failure::from_text(e),
        };
        typed.or_else(|| error.and_then(words))
    }

    pub fn on_line(&mut self, v: &Value) -> Vec<RunEvent> {
        match v["event"].as_str().unwrap_or_default() {
            "init" => {
                let sid = v["conversation_id"]
                    .as_str()
                    .or_else(|| v["init"]["conversation_id"].as_str())
                    .unwrap_or_default()
                    .to_string();
                if !sid.is_empty() {
                    self.session_id = Some(sid.clone());
                }
                if let Some(m) = v["init"]["model"].as_str().filter(|s| !s.is_empty()) {
                    self.model = Some(m.to_string());
                }
                let runtime = if self.runtime_name.is_empty() {
                    "antigravity".to_string()
                } else {
                    self.runtime_name.clone()
                };
                vec![RunEvent::Session {
                    session_id: sid,
                    runtime,
                    model: self.model.clone(),
                    effort: None,
                }]
            }
            "step_update" => self.on_step_update(&v["step_update"]),
            "result" => self.on_result(&v["result"]),
            _ => vec![],
        }
    }

    fn on_step_update(&mut self, u: &Value) -> Vec<RunEvent> {
        if let Some(sid) = u["conversation_id"].as_str().filter(|s| !s.is_empty()) {
            self.session_id.get_or_insert_with(|| sid.to_string());
        }
        let idx = u["step_index"].as_u64().unwrap_or(0);
        let state = u["state"].as_str().unwrap_or_default();
        let step_type = u["step_type"].as_str().unwrap_or_default();
        let turn_id = self.turn();
        let item_id = format!("s{idx}");

        if step_type == "agent_response" {
            let mut out = vec![];
            if let Some(delta) = u["text_delta"].as_str().filter(|s| !s.is_empty()) {
                self.msg_text.entry(idx).or_default().push_str(delta);
                out.push(RunEvent::MessageDelta {
                    item_id: item_id.clone(),
                    turn_id: turn_id.clone(),
                    text: delta.to_string(),
                });
            }
            if state == "DONE" {
                let text = self.msg_text.remove(&idx).unwrap_or_default();
                if !text.is_empty() {
                    self.last_result = Some(text.clone());
                    self.msg_emitted = true;
                    out.push(RunEvent::Message {
                        item_id,
                        turn_id,
                        role: "assistant".into(),
                        text,
                    });
                }
            }
            return out;
        }

        if step_type == "tool" {
            let mut out = vec![];
            let info = &u["tool_info"];
            let name = u["tool_name"]
                .as_str()
                .or_else(|| info["name"].as_str())
                .unwrap_or("tool");
            let params = info.get("parameters");
            if self.tools_started.insert(idx) {
                out.push(RunEvent::ToolCall {
                    item_id: item_id.clone(),
                    turn_id: turn_id.clone(),
                    tool: name.to_string(),
                    title: tool_title(name, params),
                    input: params.cloned(),
                });
                if name == "update_steps"
                    && let Some(ev) = self.plan_from_steps(params)
                {
                    out.push(ev);
                }
            }
            if state == "DONE" {
                let err = info.get("error").filter(|e| !e.is_null());
                let ok = err.is_none();
                let output = if ok {
                    info.get("output").map(value_text).filter(|s| !s.is_empty())
                } else {
                    err.and_then(|e| {
                        e["message"]
                            .as_str()
                            .map(str::to_string)
                            .or_else(|| Some(value_text(e)))
                    })
                    .or_else(|| info.get("output").map(value_text))
                    .filter(|s| !s.is_empty())
                };
                out.push(RunEvent::ToolResult {
                    item_id: item_id.clone(),
                    turn_id: turn_id.clone(),
                    ok,
                    output: output.map(|s| super::truncate_output(&s)),
                    exit_code: None,
                });
                if ok
                    && matches!(
                        name,
                        "write_file" | "write_to_file" | "edit_file" | "replace_file_content"
                    )
                    && let Some(path) = params
                        .and_then(|p| {
                            p["Path"]
                                .as_str()
                                .or_else(|| p["TargetFile"].as_str())
                                .or_else(|| p["path"].as_str())
                        })
                        .filter(|p| !p.is_empty())
                {
                    let kind = if name.starts_with("write")
                        && params.and_then(|p| p["Overwrite"].as_bool()) != Some(true)
                        && params.and_then(|p| p["Append"].as_bool()) != Some(true)
                    {
                        "add"
                    } else {
                        "modify"
                    };
                    out.push(RunEvent::FileChange {
                        item_id: format!("{item_id}:file"),
                        turn_id,
                        changes: vec![FileChange {
                            path: path.to_string(),
                            kind: kind.into(),
                            diff: None,
                        }],
                    });
                }
            }
            return out;
        }

        if let Some(subs) = u["subagent_info"]["subagents"]
            .as_array()
            .filter(|a| !a.is_empty())
        {
            let mut out = vec![];
            if self.tools_started.insert(idx) {
                let roles: Vec<&str> = subs
                    .iter()
                    .filter_map(|s| s["role"].as_str().or_else(|| s["type_name"].as_str()))
                    .collect();
                let title = if roles.is_empty() {
                    "subagent".into()
                } else {
                    format!("subagent: {}", truncate(&roles.join(", "), 200))
                };
                out.push(RunEvent::ToolCall {
                    item_id: item_id.clone(),
                    turn_id: turn_id.clone(),
                    tool: "subagent".into(),
                    title,
                    input: Some(u["subagent_info"].clone()),
                });
            }
            if state == "DONE" {
                out.push(RunEvent::ToolResult {
                    item_id,
                    turn_id,
                    ok: true,
                    output: None,
                    exit_code: None,
                });
            }
            return out;
        }

        vec![]
    }

    fn plan_from_steps(&mut self, params: Option<&Value>) -> Option<RunEvent> {
        let steps = params?.get("steps")?.as_array()?;
        self.plan.update(steps.iter().map(|s| {
            (
                s["title"].as_str().unwrap_or_default(),
                s["status"].as_str().unwrap_or_default(),
            )
        }))
    }

    fn on_result(&mut self, r: &Value) -> Vec<RunEvent> {
        if let Some(sid) = r["conversation_id"].as_str().filter(|s| !s.is_empty()) {
            self.session_id.get_or_insert_with(|| sid.to_string());
        }
        let status = r["status"].as_str().unwrap_or("ERROR");
        let is_error = status != "SUCCESS";
        let resp = r["response"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let err_text = r["error"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        self.last_is_error = is_error;

        let mut out = vec![];
        let turn_id = self.turn();
        if !is_error {
            let pending = std::mem::take(&mut self.msg_text);
            for (idx, text) in pending {
                if !text.is_empty() {
                    self.last_result = Some(text.clone());
                    self.msg_emitted = true;
                    out.push(RunEvent::Message {
                        item_id: format!("s{idx}"),
                        turn_id: turn_id.clone(),
                        role: "assistant".into(),
                        text,
                    });
                }
            }
            if !self.msg_emitted
                && let Some(text) = &resp
            {
                self.last_result = Some(text.clone());
                self.msg_emitted = true;
                out.push(RunEvent::Message {
                    item_id: format!("r{}", self.turn_n),
                    turn_id: turn_id.clone(),
                    role: "assistant".into(),
                    text: text.clone(),
                });
            } else if let Some(text) = &resp {
                self.last_result = Some(text.clone());
            }
        } else {
            self.msg_text.clear();
            let err_msg = err_text.clone().or(resp.clone());
            if let Some(t) = &err_msg {
                self.last_result = Some(t.clone());
                self.failure = crate::failure::from_text(t);
            }
        }

        let u = &r["usage"];
        if u.is_object() {
            let input = u["input_tokens"].as_u64().unwrap_or(0);
            let output = u["output_tokens"].as_u64().unwrap_or(0);
            let cache_read = u["cache_read_tokens"].as_u64().unwrap_or(0);
            let models = self
                .model
                .clone()
                .map(|m| {
                    vec![ModelUsage {
                        model: m,
                        input_tokens: input,
                        output_tokens: output,
                        cache_read_tokens: (cache_read > 0).then_some(cache_read),
                        cache_write_tokens: None,
                        cost_usd: None,
                    }]
                })
                .unwrap_or_default();
            self.usage = Some(Usage {
                input_tokens: input + cache_read,
                output_tokens: output,
                cost_usd: None,
                models,
            });
        }

        let done = self.open.take().unwrap_or_else(|| "t0".into());
        out.push(RunEvent::TurnCompleted {
            turn_id: done,
            status: if is_error { "failed" } else { "completed" }.into(),
            error: if is_error { err_text.or(resp) } else { None },
        });
        out
    }
}

fn tool_title(name: &str, params: Option<&Value>) -> String {
    let pick = params.and_then(|input| {
        [
            "CommandLine",
            "command",
            "Path",
            "TargetFile",
            "file_path",
            "path",
            "query",
            "description",
            "toolSummary",
            "ToolName",
        ]
        .iter()
        .find_map(|k| input[*k].as_str())
    });
    match pick {
        Some(p) => format!("{name}: {}", truncate(p, 200)),
        None => name.to_string(),
    }
}

pub fn brain_dir(spec: &RunSpec) -> PathBuf {
    spec.home().join(".gemini/antigravity-cli/brain")
}

pub fn prepare_resume(brain: &Path, session_id: &str) -> bool {
    super::valid_session_id(session_id) && brain.join(session_id).is_dir()
}

pub fn find_session_file(brain: &Path, session_id: &str) -> Option<PathBuf> {
    if !super::valid_session_id(session_id) {
        return None;
    }
    let f = brain
        .join(session_id)
        .join(".system_generated/logs/transcript.jsonl");
    f.is_file().then_some(f)
}

fn user_line(text: &str) -> Value {
    json!({ "event": "user", "message": { "content": text } })
}

fn first_prompt(spec: &RunSpec, prompt: &str) -> String {
    match &spec.note {
        Some(note) => format!("{note}\n\n{prompt}"),
        None => prompt.to_string(),
    }
}

/// Installs `<cwd>/.agents/hooks.json` for a gated run (preserving any existing file) and marks it
/// in the repo's `info/exclude`, restoring both when dropped.
struct AntigravityHooksGuard {
    hooks_path: PathBuf,
    agents_dir: PathBuf,
    had_agents_dir: bool,
    prev_hooks: Option<Vec<u8>>,
    exclude_path: Option<PathBuf>,
    prev_exclude: Option<Vec<u8>>,
}

impl AntigravityHooksGuard {
    fn install(cwd: &Path, chat_run: &Path) -> std::io::Result<Self> {
        let agents_dir = cwd.join(".agents");
        let had_agents_dir = agents_dir.exists();
        let hooks_path = agents_dir.join("hooks.json");
        let prev_hooks = std::fs::read(&hooks_path).ok();

        let next = match prev_hooks
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        {
            Some(Value::Object(mut obj)) => {
                obj.insert(
                    crate::gates::ANTIGRAVITY_HOOK_NAME.into(),
                    crate::gates::antigravity_gate_entry(chat_run),
                );
                Value::Object(obj)
            }
            _ => crate::gates::antigravity_hooks(chat_run),
        };

        std::fs::create_dir_all(&agents_dir)?;
        std::fs::write(&hooks_path, serde_json::to_vec_pretty(&next)?)?;

        let (exclude_path, prev_exclude) = exclude_hooks(cwd);
        Ok(Self {
            hooks_path,
            agents_dir,
            had_agents_dir,
            prev_hooks,
            exclude_path,
            prev_exclude,
        })
    }
}

impl Drop for AntigravityHooksGuard {
    fn drop(&mut self) {
        match &self.prev_hooks {
            Some(bytes) => {
                let _ = std::fs::write(&self.hooks_path, bytes);
            }
            None => {
                let _ = std::fs::remove_file(&self.hooks_path);
                if !self.had_agents_dir {
                    let _ = std::fs::remove_dir(&self.agents_dir);
                }
            }
        }
        if let Some(path) = &self.exclude_path {
            match &self.prev_exclude {
                Some(bytes) => {
                    let _ = std::fs::write(path, bytes);
                }
                None => {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

fn exclude_hooks(cwd: &Path) -> (Option<PathBuf>, Option<Vec<u8>>) {
    let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--git-path", "info/exclude"])
        .output()
    else {
        return (None, None);
    };
    if !out.status.success() {
        return (None, None);
    }
    let rel = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if rel.is_empty() {
        return (None, None);
    }
    let p = Path::new(&rel);
    let exclude = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    };
    let prev = std::fs::read(&exclude).ok();
    let existing = prev
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    if existing.lines().any(|l| l.trim() == ".agents/hooks.json") {
        return (None, None);
    }
    if let Some(parent) = exclude.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(".agents/hooks.json\n");
    if std::fs::write(&exclude, updated).is_err() {
        return (None, None);
    }
    (Some(exclude), prev)
}

impl Runtime for AntigravityRuntime {
    fn start(
        &self,
        spec: RunSpec,
        emit: Emit,
        control: mpsc::UnboundedReceiver<Control>,
    ) -> BoxFuture<Outcome> {
        Box::pin(run(spec, emit, control))
    }
}

async fn run(spec: RunSpec, emit: Emit, mut control: mpsc::UnboundedReceiver<Control>) -> Outcome {
    if spec.aside {
        return Outcome::failed("antigravity does not support read-only side chat runs");
    }

    let brain = brain_dir(&spec);
    let resume = spec
        .resume_session_id
        .clone()
        .filter(|s| prepare_resume(&brain, s));
    let full = spec
        .full_prompt
        .as_deref()
        .filter(|_| spec.resume_session_id.is_some() && resume.is_none());
    let resume_missed = full.is_some();
    let prompt_body = match (full, spec.resume_session_id.is_some() && resume.is_none()) {
        (Some(full), _) => full.to_string(),
        (None, true) => super::lost_session_prompt(&spec.prompt),
        (None, false) => spec.prompt.clone(),
    };
    let first = first_prompt(&spec, &prompt_body);

    let mut args: Vec<String> = [
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--dangerously-skip-permissions",
        "--disable-slash-commands",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    if let Some(sid) = &resume {
        args.push("--conversation".into());
        args.push(sid.clone());
    }
    let chosen_model = spec.model.clone().or(spec.cfg.model.clone());
    if let Some(m) = &chosen_model {
        args.push("--model".into());
        args.push(m.clone());
    }
    args.extend(spec.cfg.args.iter().cloned());

    let _hooks_guard = match &spec.gate_hook {
        Some(link) => match AntigravityHooksGuard::install(&spec.cwd, link) {
            Ok(g) => Some(g),
            Err(e) => return Outcome::failed(format!("cannot install the approval hook: {e}")),
        },
        None => None,
    };

    let program = spec.cfg.command();
    let mut p = match Proc::spawn(&spec, &program, &args) {
        Ok(p) => p,
        Err(e) => return Outcome::failed(format!("cannot start {program}: {e}")),
    };

    let mut norm = AntigravityNormalizer::new(spec.runtime_name.clone(), chosen_model);
    if let Some(sid) = &resume {
        norm.session_id = Some(sid.clone());
    }
    for ev in norm.queue_turn() {
        let _ = emit.send(ev);
    }
    if let Err(e) = p.write_json(&user_line(&first)).await {
        return Outcome::failed(format!("antigravity: {e}"));
    }

    let mut queued: VecDeque<String> = VecDeque::new();
    let mut control_open = true;
    let mut exited_early = false;

    loop {
        tokio::select! {
            line = p.next_line() => {
                let Some(line) = line else {
                    exited_early = norm.open_turns() > 0;
                    break;
                };
                let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                for ev in norm.on_line(&v) {
                    let _ = emit.send(ev);
                }
                if v["event"] == "result" && norm.open_turns() == 0 {
                    super::codex::take_late_input(&mut control, &mut queued, &emit);
                    if norm.last_is_error || queued.is_empty() {
                        break;
                    }
                    let text = queued.drain(..).collect::<Vec<_>>().join("\n\n");
                    for ev in norm.queue_turn() {
                        let _ = emit.send(ev);
                    }
                    if p.write_json(&user_line(&text)).await.is_err() {
                        exited_early = true;
                        break;
                    }
                }
            }
            c = control.recv(), if control_open => {
                let Some(c) = c else { control_open = false; continue };
                match c {
                    Control::Input { input_id, text } => {
                        let _ = emit.send(RunEvent::InputAccepted { input_id });
                        if norm.open_turns() > 0 {
                            queued.push_back(text);
                        } else {
                            for ev in norm.queue_turn() {
                                let _ = emit.send(ev);
                            }
                            if p.write_json(&user_line(&text)).await.is_err() {
                                exited_early = true;
                                break;
                            }
                        }
                    }
                    Control::Approval { .. } => {}
                    Control::Cancel => {
                        let code = p.kill_group(Duration::from_secs(3)).await;
                        let sid = norm.session_id.clone();
                        return Outcome {
                            status: Status::Cancelled,
                            exit_code: code,
                            result_text: norm.last_result,
                            error: None,
                            session_file: sid.as_deref().and_then(|s| find_session_file(&brain, s)),
                            session_id: sid,
                            usage: norm.usage,
                            failure: None,
                            resume_missed,
                        };
                    }
                }
            }
        }
    }

    let code = p.finish(Duration::from_secs(5)).await;
    let sid = norm.session_id.clone();
    let failed = exited_early || norm.last_is_error || norm.last_result.is_none();
    let error = if exited_early {
        Some(format!("{EXITED_EARLY}{}", p.stderr_tail()))
    } else if failed {
        norm.last_result.clone()
    } else {
        None
    };

    Outcome {
        status: if failed {
            Status::Failed
        } else {
            Status::Succeeded
        },
        exit_code: code,
        failure: if failed {
            norm.failure_of(error.as_deref())
        } else {
            None
        },
        error,
        result_text: norm.last_result,
        session_file: sid.as_deref().and_then(|s| find_session_file(&brain, s)),
        session_id: sid,
        usage: norm.usage,
        resume_missed,
    }
}
