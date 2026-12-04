//! The daemon loop: one task owns all state (link, runs, buffers, timers).

use crate::config::Config;
use crate::health;
use crate::proto::*;
use crate::run::{RunCtl, RunCtx, RunMsg};
use crate::runtime::Control;
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

macro_rules! log {
    ($($a:tt)*) => {
        crate::problems::log(format_args!($($a)*))
    };
}

/// A log line that is a warning or an error: also kept for 最近的问题 (机 5.4, `problems`).
macro_rules! warn {
    ($($a:tt)*) => {
        crate::problems::warn(format_args!($($a)*))
    };
}

/// What to do about a machine token the server does not take. Names the file, never the token.
fn token_hint(cfg: &Config) -> String {
    format!(
        "check token_file {} or add this computer again in the app",
        cfg.token_file.display()
    )
}

/// Why the link did not open, with what to do when the server said no.
fn connect_error(e: &tokio_tungstenite::tungstenite::Error, cfg: &Config) -> String {
    use tokio_tungstenite::tungstenite::Error;
    match e {
        Error::Http(res) => match res.status().as_u16() {
            s @ (401 | 403) => format!(
                "connect: the server refused the machine token (HTTP {s}): {}",
                token_hint(cfg)
            ),
            404 => format!(
                "connect: HTTP 404: no machine link at {}: check server_url in the config",
                cfg.server_url
            ),
            s => format!("connect: the server answered HTTP {s}"),
        },
        e => format!("connect: {e}"),
    }
}

/// Why the server closed the link: its close code and reason (docs/machine-protocol.md,
/// "Close codes"), with what to do for the codes that a retry does not cure.
fn closed_reason(frame: Option<(u16, &str)>, cfg: &Config) -> String {
    let Some((code, reason)) = frame else {
        return "closed by server".into();
    };
    // The reason is the server's text: one line, cut.
    let reason: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    let said = if reason.is_empty() {
        format!("closed by server (code {code})")
    } else {
        format!("closed by server (code {code}: {reason})")
    };
    match code {
        4001 => format!("{said}: {}", token_hint(cfg)),
        4002 => format!(
            "{said}: another daemon is running with this computer's token; stop one of them"
        ),
        _ => said,
    }
}

/// Frames buffered per run before message deltas are dropped (finals are always kept).
const BUFFER_SOFT_CAP: usize = 20_000;

/// `hello.machine.features`: the 1.1 work this daemon does (docs/machine-protocol.md).
pub const FEATURES: &[&str] = &[
    feature::PAUSE,
    feature::ANSWER,
    feature::ASIDE,
    feature::ACCEPTANCE,
    feature::INTERACT,
    feature::OUTPUT,
    feature::RESUME,
    feature::CONTEXT,
    feature::GROUPS,
    feature::EFFORT,
    feature::GATES,
    feature::GITHUB,
    // A VM run's git and gh use the host's GitHub sign-in; `metrics.github`.
    feature::GITHUB_HOST,
    // Every executor runs a person's commands (local: as the daemon's user; a VM: as another
    // user, and `takeover-isolated` says so).
    feature::TAKEOVER,
    feature::SIGN_IN_CONFIRMED,
    // `machine.limits`: how many runs at once comes from the app.
    feature::LIMITS,
];

/// `hello.machine.features`: [`FEATURES`], and those of a machine key (`keyed`) and of a VM
/// host (`vm`). No "homes": this daemon keeps no member homes.
fn hello_features(keyed: bool, vm: bool) -> Vec<String> {
    FEATURES
        .iter()
        .copied()
        .chain(keyed.then_some(feature::ACCOUNTS))
        .chain(keyed.then_some(feature::ASK_KEYS))
        .chain(vm.then_some(feature::TAKEOVER_ISOLATED))
        .map(str::to_string)
        .collect()
}

/// `run.done.error` of a run found unfinished at start: the server continues it in its session.
pub const DAEMON_RESTARTED: &str = "daemon restarted";

/// A run the daemon's own stop cancelled ends as `daemon restarted` (with the session it was
/// resuming when the CLI reported none), so the server continues it rather than stopping it.
fn interrupted_by_stop(d: &mut RunDone, resumed: Option<&str>) {
    if d.status != "cancelled" {
        return;
    }
    d.status = "failed".into();
    d.error = Some(DAEMON_RESTARTED.into());
    if d.session_id.is_none() {
        d.session_id = resumed.map(str::to_string);
    }
}

/// `run.resume.note` limit (docs/machine-protocol.md).
const MAX_RESUME_NOTE: usize = 2000;

fn hello_capabilities(vm_enabled: bool, caps: &[String]) -> Option<Vec<String>> {
    if vm_enabled {
        return None;
    }
    let normalized = crate::sys::normalize_capabilities(caps);
    (!normalized.is_empty()).then_some(normalized)
}

enum LinkEvent {
    /// The link is up, with the CLIs and host capabilities found for its `hello`.
    Up(
        u64,
        mpsc::UnboundedSender<String>,
        Vec<CliInfo>,
        Vec<String>,
    ),
    Frame(u64, String),
    Closed(u64, String),
}

/// A key saved while runs go on is masked in their frames too: each run's redactor copied the
/// daemon's rules when it started, so the new value is added to its own list.
fn mask_in_runs(runs: &HashMap<String, RunEntry>, value: &str) {
    for r in runs.values() {
        r.redactor.add(value);
    }
}

struct RunEntry {
    control: mpsc::UnboundedSender<RunCtl>,
    next_seq: u64,
    /// Sequenced frames the server has not acked yet, in seq order.
    buffer: VecDeque<(u64, bool, String)>,
    done: bool,
    finished: bool,
    orphan: bool,
    log: Option<std::fs::File>,
    /// `chat-run` outputs waiting for `run.output.result`.
    outputs: Arc<crate::chat_run::Outputs>,
    /// The run's own redactor: the daemon's rules and the values the run learns (its GitHub
    /// tokens).
    redactor: Arc<crate::redact::Redactor>,
    /// The runtime the run uses; None for a run recovered after a restart.
    runtime: Option<String>,
    /// The server asked to stop the run (`run.cancel`, or it no longer holds it).
    cancel_asked: bool,
    /// The CLI session the run was assigned to resume, for a `run.done` without a session.
    resume_session: Option<String>,
}

pub struct Daemon {
    cfg: Arc<Config>,
    token: Arc<String>,
    /// Masks secrets in every frame a run sends (run events, run.done, run.session).
    redactor: Arc<crate::redact::Redactor>,
    /// The CLIs of the last `hello`; a run's effort must be one its CLI reported there.
    clis: Vec<CliInfo>,
    /// Host capabilities probed at connect when `cfg.vm.is_none()`.
    capabilities: Vec<String>,
    runs: HashMap<String, RunEntry>,
    recent: VecDeque<String>,
    recent_set: HashSet<String>,
    epoch: u64,
    link: Option<mpsc::UnboundedSender<String>>,
    welcomed: bool,
    /// Feature "limits": how many runs at once as set in the app; None = the config's.
    run_limit: Option<u32>,
    connecting: bool,
    backoff_ms: u64,
    /// When the last heartbeat tick came, on the clock that counts the time the machine was
    /// asleep and that a change of the date does not move ([`crate::sys::since_boot`]).
    last_beat: Duration,
    next_connect: tokio::time::Instant,
    last_rx: Instant,
    link_tx: mpsc::UnboundedSender<LinkEvent>,
    run_tx: mpsc::UnboundedSender<(String, RunMsg)>,
    /// Where runs execute.
    exec: Arc<dyn crate::executor::Executor>,
    /// Host and VM numbers for the heartbeat.
    sampler: crate::metrics::Sampler,
    /// Feature "accounts": the machine key (None turns the feature off), the API keys, the
    /// sign-ins in progress and their status channel, usage and who each CLI is signed in as.
    machine_key: Option<Arc<crate::accounts::MachineKey>>,
    keys: crate::accounts::SecretStore,
    logins: HashMap<String, mpsc::UnboundedSender<crate::accounts::LoginCtl>>,
    login_tx: mpsc::UnboundedSender<crate::proto::LoginStatus>,
    usage: Arc<std::sync::Mutex<Vec<crate::proto::CliUsage>>>,
    accounts: Arc<std::sync::Mutex<HashMap<String, crate::accounts::SignIn>>>,
    /// Runtimes whose last run failed because the CLI is not signed in, and since when: they
    /// report `logged_out` until the CLI's status check says signed in again (模 3.2).
    signed_out: Arc<std::sync::Mutex<HashMap<String, Instant>>>,
    /// Runtimes whose last run succeeded: their `logged_in` is certain (feature
    /// "sign-in-confirmed").
    worked: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// Values masked besides the config's: every key this process has held.
    key_values: Vec<String>,
    /// The daemon is shutting down: the runs it stops itself end as `daemon restarted`.
    stopping: bool,
    /// Feature "github-host": the computer's GitHub sign-in as last looked at.
    github: Arc<std::sync::Mutex<Option<chat_protocol::machine::MachineGithub>>>,
}

pub async fn run(cfg: Config, shutdown: impl Future<Output = ()>) -> Result<(), String> {
    let token = cfg.read_token()?;
    let _ = std::fs::create_dir_all(crate::workspace::runs_dir(&cfg));
    let (link_tx, mut link_rx) = mpsc::unbounded_channel();
    let (run_tx, mut run_rx) = mpsc::unbounded_channel();
    let keys = crate::accounts::SecretStore::load(&cfg);
    let key_values = keys.values();
    let redactor = Arc::new(crate::redact::Redactor::for_daemon_with(
        &cfg,
        &token,
        &key_values,
    ));
    let machine_key = crate::accounts::MachineKey::load_or_create(&cfg).map(Arc::new);
    let (login_tx, mut login_rx) = mpsc::unbounded_channel();
    let exec = crate::executor::for_config(&cfg);
    let mut d = Daemon {
        cfg: Arc::new(cfg),
        token: Arc::new(token),
        redactor,
        clis: vec![],
        capabilities: vec![],
        runs: HashMap::new(),
        recent: VecDeque::new(),
        recent_set: HashSet::new(),
        epoch: 0,
        link: None,
        welcomed: false,
        run_limit: None,
        connecting: false,
        backoff_ms: 500,
        last_beat: crate::sys::since_boot(),
        next_connect: tokio::time::Instant::now(),
        last_rx: Instant::now(),
        link_tx,
        run_tx,
        exec,
        sampler: crate::metrics::Sampler::new(),
        machine_key,
        keys,
        logins: HashMap::new(),
        login_tx,
        usage: Arc::new(std::sync::Mutex::new(vec![])),
        accounts: Arc::new(std::sync::Mutex::new(HashMap::new())),
        signed_out: Arc::new(std::sync::Mutex::new(HashMap::new())),
        worked: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
        key_values,
        stopping: false,
        github: Arc::default(),
    };
    d.read_accounts();
    d.recover();
    {
        let cfg = d.cfg.clone();
        let active: Vec<String> = d.runs.keys().cloned().collect();
        // No CLI runs yet: every request folder is left from a crash.
        let swept = crate::workspace::sweep_spools(&cfg, &[]);
        if swept > 0 {
            log!("removed {swept} chat-run request folders left from a crash");
        }
        // No CLI runs yet: every sign-in copy is left from a crash.
        let swept = crate::vm_login::sweep_auth(&cfg, &[]);
        if swept > 0 {
            log!("removed the sign-in copies {swept} runs left");
        }
        tokio::spawn(async move {
            crate::workspace::cleanup(&cfg, &active).await;
        });
    }
    let hb = Duration::from_secs(d.cfg.heartbeat_secs.max(1));
    let mut heartbeat = tokio::time::interval_at(tokio::time::Instant::now() + hb, hb);
    let mut cleanup = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(1800),
        Duration::from_secs(1800),
    );
    // A new program file (the app updated itself): restart once no run is active.
    let mut exe = crate::selfupdate::Watch::current();
    let mut update_check =
        tokio::time::interval_at(tokio::time::Instant::now() + UPDATE_CHECK, UPDATE_CHECK);
    // A daemon installed on its own (a Linux host) also fetches new releases itself.
    let mut updater = match crate::selfupdate::Updater::new(d.cfg.self_update) {
        Ok(u) => Some(u),
        Err(off) => {
            // Only what the owner should act on is one of 最近的问题.
            if off.problem {
                warn!("self-update off: {}", off.why);
            } else {
                log!("self-update off: {}", off.why);
            }
            None
        }
    };
    let (release_tx, mut release_rx) = mpsc::unbounded_channel();
    let mut release_check = tokio::time::interval_at(
        tokio::time::Instant::now() + crate::selfupdate::FIRST_CHECK,
        crate::selfupdate::CHECK_EVERY,
    );
    // At start, every 10 minutes and when a push was refused.
    let mut github_tick = tokio::time::interval(crate::metrics::GITHUB_EVERY);
    let mut usage_tick = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(5),
        crate::usage::EVERY,
    );
    tokio::pin!(shutdown);
    log!("daemon started: {} runtimes", d.cfg.runtimes.len());
    loop {
        let reconnect_at = d.next_connect;
        tokio::select! {
            _ = &mut shutdown => break,
            _ = tokio::time::sleep_until(reconnect_at), if d.link.is_none() && !d.connecting => d.connect(),
            Some(ev) = link_rx.recv() => d.on_link(ev),
            Some((id, msg)) = run_rx.recv() => d.on_run(id, msg),
            _ = heartbeat.tick() => d.heartbeat(hb),
            Some(st) = login_rx.recv() => d.on_login_status(st),
            _ = usage_tick.tick(), if d.machine_key.is_some() => d.read_accounts(),
            _ = github_tick.tick() => d.check_github(),
            _ = crate::github::recheck().notified() => d.check_github(),
            _ = release_check.tick(), if updater.as_ref().is_some_and(|u| u.wants_check()) => {
                if let Some(u) = updater.as_mut() {
                    u.check(d.cfg.server_url.clone(), d.token.clone(), release_tx.clone());
                }
            }
            Some(r) = release_rx.recv() => {
                match updater.as_mut().map(|u| u.checked(r)) {
                    Some(Ok(Some(line))) => log!("{line}"),
                    Some(Err(e)) => warn!("{e}"),
                    _ => {}
                }
            }
            _ = update_check.tick() => {
                // While runs are active the change stays ready; the next idle check restarts.
                if exe.as_mut().is_some_and(|w| w.check()) && d.active_count() == 0 {
                    log!("a new version of the daemon is installed; restarting");
                    break;
                }
                // A downloaded release goes in only while no run is active.
                if d.active_count() == 0 {
                    match updater.as_mut().map(|u| u.install_when_idle(exe.as_ref())) {
                        Some(Ok(true)) => {
                            log!("installed a new version of the daemon; restarting");
                            break;
                        }
                        Some(Err(e)) => warn!("self-update: {e}"),
                        _ => {}
                    }
                }
            }
            _ = cleanup.tick() => {
                let cfg = d.cfg.clone();
                let active: Vec<String> = d.runs.keys().cloned().collect();
                crate::workspace::sweep_spools(&cfg, &active);
                tokio::spawn(async move { crate::workspace::cleanup(&cfg, &active).await; });
            }
        }
    }
    // Shutdown: stop every run and give them a moment to report and the server a moment to
    // ack their last frames (run.done), so it shows the runs as stopped, not lost.
    log!("daemon stopping");
    // The runs this stop interrupts end as `daemon restarted`, so BotDesk continues them in
    // their sessions when the daemon is back (a computer restart or a service restart, 盯 1.7).
    d.stopping = true;
    for r in d.runs.values() {
        let _ = r.control.send(Control::Cancel.into());
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while d
        .runs
        .values()
        .any(|r| !r.done || (d.welcomed && !r.orphan && !r.buffer.is_empty()))
    {
        tokio::select! {
            Some((id, msg)) = run_rx.recv() => d.on_run(id, msg),
            Some(ev) = link_rx.recv() => d.on_link(ev),
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    Ok(())
}

/// How often the daemon looks for a new version of its own program file.
const UPDATE_CHECK: Duration = Duration::from_secs(60);

/// Unfinished runs are recovered at start; finished ones too when they ended this recently
/// (the server may not have acked their last frames).
const RECOVER_FINISHED_MS: u64 = 3_600_000;

impl Daemon {
    /// Rebuilds run state after a restart from `run.json` and `events.jsonl`: stops CLIs left
    /// running, ends unfinished runs with `run.done` (failed: daemon restarted, with the CLI
    /// session the run reported, so the server continues it in that session) and a failed
    /// `run.session`, and keeps the frames the server may not have, for replay after welcome.
    fn recover(&mut self) {
        let Ok(rd) = std::fs::read_dir(crate::workspace::runs_dir(&self.cfg)) else {
            return;
        };
        let now = now_ms();
        for e in rd.flatten() {
            let dir = e.path();
            let id = e.file_name().to_string_lossy().to_string();
            if !valid_run_id(&id) {
                continue;
            }
            let Some(mut meta) = crate::workspace::read_meta(&dir) else {
                continue;
            };
            let unfinished = meta.finished_at.is_none();
            if !unfinished
                && meta
                    .finished_at
                    .is_some_and(|f| now.saturating_sub(f) > RECOVER_FINISHED_MS)
            {
                continue;
            }
            if unfinished {
                self.exec.kill_leftover(&meta);
            }
            let log_path = dir.join("events.jsonl");
            let mut buffer: VecDeque<(u64, bool, String)> = VecDeque::new();
            let (mut has_done, mut has_session, mut last) = (false, false, 0u64);
            // The CLI session the run reported last: the server resumes it (盯 1.7).
            let mut session_id: Option<String> = None;
            for line in std::fs::read_to_string(&log_path)
                .unwrap_or_default()
                .lines()
            {
                // A crash can cut the last line: skip what does not parse.
                let Ok(up) = serde_json::from_str::<Up>(line) else {
                    continue;
                };
                let Some(seq) = up.seq() else { continue };
                has_done |= matches!(up, Up::RunDone(_));
                has_session |= matches!(up, Up::RunSession(_));
                if let Up::RunEvent {
                    event: RunEvent::Session { session_id: s, .. },
                    ..
                } = &up
                {
                    session_id = Some(s.clone());
                }
                let delta = matches!(
                    up,
                    Up::RunEvent {
                        event: RunEvent::MessageDelta { .. },
                        ..
                    }
                );
                last = last.max(seq);
                buffer.push_back((seq, delta, line.to_string()));
            }
            if buffer.len() > BUFFER_SOFT_CAP {
                buffer.retain(|(_, d, _)| !d);
            }
            if !unfinished && buffer.is_empty() {
                continue;
            }
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .ok();
            let mut add = |up: Up, buffer: &mut VecDeque<(u64, bool, String)>, seq: u64| {
                if let Ok(text) = serde_json::to_string(&up) {
                    if let Some(f) = log.as_mut() {
                        let _ = writeln!(f, "{text}");
                    }
                    buffer.push_back((seq, false, text));
                }
            };
            if !has_done {
                last += 1;
                add(
                    Up::RunDone(RunDone {
                        run_id: id.clone(),
                        seq: last,
                        at: now,
                        status: "failed".into(),
                        exit_code: None,
                        result_text: None,
                        summary: None,
                        error: Some(DAEMON_RESTARTED.into()),
                        // A resumed run that ended before its CLI reported a session: the one
                        // it resumed.
                        session_id: session_id.or(meta.resume_session_id.clone()),
                        usage: None,
                        duration_ms: now.saturating_sub(meta.started_at),
                        code: None,
                        resume_missed: None,
                        prs: None,
                        failure: Some(crate::proto::RunFailure::new(
                            crate::proto::failure_kind::OTHER,
                        )),
                    }),
                    &mut buffer,
                    last,
                );
            }
            if !has_session {
                last += 1;
                add(
                    Up::RunSession(RunSession {
                        run_id: id.clone(),
                        seq: last,
                        at: now,
                        ok: false,
                        source: None,
                        bytes: None,
                        gzip_bytes: None,
                        sha256: None,
                        error: Some(DAEMON_RESTARTED.into()),
                    }),
                    &mut buffer,
                    last,
                );
            }
            if unfinished {
                meta.finished_at = Some(now);
                crate::workspace::write_meta(&dir, &meta);
            }
            log!("run {id} recovered: {} frames to replay", buffer.len());
            let (control, _) = mpsc::unbounded_channel();
            self.runs.insert(
                id,
                RunEntry {
                    control,
                    next_seq: last + 1,
                    buffer,
                    done: true,
                    finished: true,
                    orphan: false,
                    log: None,
                    outputs: Arc::default(),
                    redactor: Arc::new(self.redactor.for_run()),
                    runtime: None,
                    cancel_asked: false,
                    resume_session: None,
                },
            );
        }
    }

    /// `takeover_url` from the config, only when redaction leaves it unchanged (a URL with a
    /// password or a token never leaves the machine).
    fn takeover_url(&self) -> Option<String> {
        let url = self.cfg.takeover_url.as_deref()?.trim();
        if url.is_empty() || crate::config::takeover_url_problem(url).is_some() {
            return None;
        }
        if self.redactor.text(url) != url {
            warn!("takeover_url not reported: it looks like it holds a secret");
            return None;
        }
        Some(url.to_string())
    }

    fn active_count(&self) -> u32 {
        self.runs.values().filter(|r| !r.done).count() as u32
    }

    fn cursors(&self) -> Vec<RunCursor> {
        let mut v: Vec<RunCursor> = self
            .runs
            .iter()
            .filter(|(_, r)| !r.orphan)
            .map(|(id, r)| RunCursor {
                run_id: id.clone(),
                last_seq: r.next_seq.saturating_sub(1),
                done: r.done,
                active: if r.done { None } else { crate::run::active(id) },
            })
            .collect();
        v.sort_by(|a, b| a.run_id.cmp(&b.run_id));
        v
    }

    fn connect(&mut self) {
        self.connecting = true;
        self.epoch += 1;
        let epoch = self.epoch;
        let url = self.cfg.ws_url();
        let token = self.token.clone();
        let tx = self.link_tx.clone();
        let cfg = self.cfg.clone();
        tokio::spawn(async move {
            // Each hello reports what the CLIs can run now (feature `effort`) and host
            // capabilities: asked before the link opens, so the server never waits for the hello.
            let (clis, capabilities) = tokio::join!(
                health::discover_clis(&cfg),
                crate::sys::host_capabilities(cfg.vm.is_some()),
            );
            let mut req = match url.as_str().into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(LinkEvent::Closed(epoch, format!("bad url: {e}")));
                    return;
                }
            };
            let Ok(auth) = format!("Bearer {token}").parse() else {
                let _ = tx.send(LinkEvent::Closed(epoch, "bad token".into()));
                return;
            };
            req.headers_mut().insert("Authorization", auth);
            let conn = tokio::time::timeout(
                Duration::from_secs(20),
                tokio_tungstenite::connect_async(req),
            )
            .await;
            let ws = match conn {
                Ok(Ok((ws, _))) => ws,
                Ok(Err(e)) => {
                    let _ = tx.send(LinkEvent::Closed(epoch, connect_error(&e, &cfg)));
                    return;
                }
                Err(_) => {
                    let _ = tx.send(LinkEvent::Closed(epoch, "connect timed out".into()));
                    return;
                }
            };
            let (mut sink, mut stream) = ws.split();
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
            let _ = tx.send(LinkEvent::Up(epoch, out_tx, clis, capabilities));
            let writer = tokio::spawn(async move {
                while let Some(s) = out_rx.recv().await {
                    if sink.send(Message::text(s)).await.is_err() {
                        break;
                    }
                }
                let _ = sink.close().await;
            });
            let reason = loop {
                match stream.next().await {
                    Some(Ok(Message::Text(t))) => {
                        let _ = tx.send(LinkEvent::Frame(epoch, t.to_string()));
                    }
                    Some(Ok(Message::Close(frame))) => {
                        break closed_reason(
                            frame
                                .as_ref()
                                .map(|f| (u16::from(f.code), f.reason.as_str())),
                            &cfg,
                        );
                    }
                    None => break closed_reason(None, &cfg),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break format!("read: {e}"),
                }
            };
            writer.abort();
            let _ = tx.send(LinkEvent::Closed(epoch, reason));
        });
    }

    fn drop_link(&mut self, why: &str) {
        if self.link.is_some() || self.connecting {
            warn!("link down: {why}");
        }
        self.link = None;
        self.welcomed = false;
        self.connecting = false;
        self.epoch += 1; // ignore late events of the old connection
        let jitter = crate::runtime::uuid_v4().as_bytes()[0] as u64 % (self.backoff_ms / 2 + 1);
        self.next_connect =
            tokio::time::Instant::now() + Duration::from_millis(self.backoff_ms / 2 + jitter);
        self.backoff_ms = (self.backoff_ms * 2).min(30_000);
    }

    fn send_now(&self, up: &Up) {
        if let (Some(l), Ok(s)) = (&self.link, serde_json::to_string(up)) {
            let _ = l.send(s);
        }
    }

    fn on_link(&mut self, ev: LinkEvent) {
        match ev {
            LinkEvent::Up(epoch, tx, clis, capabilities) if epoch == self.epoch => {
                self.connecting = false;
                self.clis = clis;
                self.capabilities = capabilities;
                self.link = Some(tx);
                self.last_rx = Instant::now();
                let hello = Up::Hello {
                    protocol: ProtocolV1,
                    machine: MachineInfo {
                        id: self.cfg.machine_id.clone(),
                        name: self.cfg.name.clone(),
                        labels: self.cfg.labels.clone(),
                        daemon_version: env!("CARGO_PKG_VERSION").into(),
                        os: std::env::consts::OS.into(),
                        arch: std::env::consts::ARCH.into(),
                        max_parallel_runs: self.cfg.max_parallel_runs,
                        features: Some(hello_features(
                            self.machine_key.is_some(),
                            self.cfg.vm.is_some(),
                        )),
                        takeover_url: self.takeover_url(),
                        public_key: self.machine_key.as_ref().map(|k| k.public_b64()),
                        // Feature "github": a run in a VM never has the machine's own sign-ins.
                        runs_in: Some(if self.cfg.vm.is_some() { "vm" } else { "host" }.into()),
                        capabilities: hello_capabilities(self.cfg.vm.is_some(), &self.capabilities),
                    },
                    clis: self.clis.clone(),
                    health: health::health(&self.cfg, self.active_count()),
                    runs: self.cursors(),
                };
                self.send_now(&hello);
            }
            LinkEvent::Frame(epoch, text) if epoch == self.epoch => {
                self.last_rx = Instant::now();
                match serde_json::from_str::<Down>(&text) {
                    Ok(f) => self.on_frame(f),
                    Err(e) => warn!("ignored server frame: {e}"),
                }
            }
            LinkEvent::Closed(epoch, why) if epoch == self.epoch => self.drop_link(&why),
            _ => {}
        }
    }

    fn on_frame(&mut self, f: Down) {
        if !self.welcomed && !matches!(f, Down::Welcome { .. } | Down::Error { .. }) {
            return;
        }
        match f {
            Down::Welcome {
                machine_id, runs, ..
            } => {
                if let Some(id) = &self.cfg.machine_id
                    && id != &machine_id
                {
                    warn!(
                        "the server knows this computer as machine {}, the config's machine_id is {}",
                        crate::chat_run::safe_word(&machine_id),
                        crate::chat_run::safe_word(id)
                    );
                }
                log!(
                    "connected to {} as machine {}",
                    self.cfg.server_url,
                    crate::chat_run::safe_word(&machine_id)
                );
                self.welcomed = true;
                self.backoff_ms = 500;
                let known: HashMap<String, u64> =
                    runs.into_iter().map(|r| (r.run_id, r.acked_seq)).collect();
                let ids: Vec<String> = self.runs.keys().cloned().collect();
                for id in ids {
                    match known.get(&id) {
                        Some(acked) => {
                            let r = self.runs.get_mut(&id).expect("run");
                            r.orphan = false;
                            r.outputs.acked(*acked);
                            while r.buffer.front().is_some_and(|(s, _, _)| s <= acked) {
                                r.buffer.pop_front();
                            }
                            if let Some(l) = &self.link {
                                for (_, _, s) in &r.buffer {
                                    let _ = l.send(s.clone());
                                }
                            }
                        }
                        None => {
                            // The server no longer holds this run (lease expired or it was
                            // finished there): stop it and keep nothing.
                            let r = self.runs.get_mut(&id).expect("run");
                            if !r.done {
                                log!("run {id} unknown to server: cancelling");
                                r.cancel_asked = true;
                                let _ = r.control.send(Control::Cancel.into());
                            }
                            r.orphan = true;
                            r.buffer.clear();
                        }
                    }
                    self.gc(&id);
                }
            }
            Down::HeartbeatAck { .. } => {}
            Down::RunAssign(a) => self.on_assign(a),
            Down::RunInput {
                run_id,
                input_id,
                text,
                answer,
                artifact_event,
                ..
            } => {
                if let Some(r) = self.runs.get(&run_id).filter(|r| !r.done) {
                    let text =
                        crate::input::cli_text(&text, answer.as_ref(), artifact_event.as_ref());
                    let _ = r.control.send(Control::Input { input_id, text }.into());
                }
            }
            Down::RunApproval {
                run_id,
                approval_id,
                decision,
                scope,
            } => {
                if let Some(r) = self.runs.get(&run_id) {
                    let _ = r.control.send(RunCtl::Approval {
                        approval_id,
                        approve: decision == "approve",
                        all: scope.as_deref() == Some(APPROVAL_SCOPE_RUN),
                    });
                }
            }
            Down::RunCancel { run_id, .. } => {
                if let Some(r) = self.runs.get_mut(&run_id) {
                    r.cancel_asked = true;
                    let _ = r.control.send(Control::Cancel.into());
                }
            }
            Down::RunPause { run_id, by, hold } => {
                if let Some(r) = self.runs.get(&run_id).filter(|r| !r.done) {
                    log!(
                        "run {run_id} {}",
                        if hold.is_some() {
                            "taken over"
                        } else {
                            "paused"
                        }
                    );
                    let _ = r.control.send(RunCtl::Pause { by, hold });
                }
            }
            Down::RunResume { run_id, note } => {
                if let Some(r) = self.runs.get(&run_id).filter(|r| !r.done) {
                    log!("run {run_id} resumed");
                    let note = note.map(|n| n.chars().take(MAX_RESUME_NOTE).collect());
                    let _ = r.control.send(RunCtl::Resume { note });
                }
            }
            Down::Ack { run_id, seq } => {
                if let Some(r) = self.runs.get_mut(&run_id) {
                    r.outputs.acked(seq);
                    while r.buffer.front().is_some_and(|(s, _, _)| *s <= seq) {
                        r.buffer.pop_front();
                    }
                    self.gc(&run_id);
                }
            }
            Down::Error { error } if error.code == "unauthorized" => warn!(
                "server error {}: {}: {}",
                error.code,
                error.message,
                token_hint(&self.cfg)
            ),
            Down::Error { error } => warn!("server error {}: {}", error.code, error.message),
            // 1.1 interaction loop: one `<teamchat-event>` user turn; the runtime answers
            // `input.accepted` as for `run.input`. A run that has ended takes nothing (BotDesk
            // starts a follow-up run).
            Down::RunAnswer(a) => {
                if let Some(r) = self.runs.get(&a.run_id).filter(|r| !r.done) {
                    let text = crate::input::answer_envelope(&a);
                    let input_id = a.input_id;
                    let _ = r.control.send(Control::Input { input_id, text }.into());
                }
            }
            Down::RunInteraction(i) => {
                if let Some(r) = self.runs.get(&i.run_id).filter(|r| !r.done) {
                    let text = crate::input::interaction_envelope(&i);
                    let input_id = i.input_id;
                    let _ = r.control.send(Control::Input { input_id, text }.into());
                }
            }
            Down::AccountLogin {
                login_id,
                runtime,
                op,
                code,
            } => self.on_account_login(login_id, runtime, op, code),
            Down::SecretSet {
                name,
                sealed,
                members,
                ask,
            } => self.on_secret_set(&name, &sealed, members, ask),
            Down::SecretDelete { name } => {
                if let Err(e) = self.keys.delete(&name) {
                    warn!("key {}: {e}", crate::chat_run::safe_word(&name));
                } else {
                    log!("key {} removed", crate::chat_run::safe_word(&name));
                }
            }
            // Feature "homes" (#227): this daemon keeps no member homes.
            Down::HomeClear { .. } => log!("home.clear: homes are gone in this version"),
            // Feature "limits": kept in memory; the server sends it again after every welcome.
            Down::MachineLimits { max_parallel_runs } => {
                let n = max_parallel_runs.filter(|n| (1..=1000).contains(n));
                if n != self.run_limit {
                    log!(
                        "run limit: {}",
                        n.map_or_else(
                            || format!("{} (config)", self.cfg.max_parallel_runs),
                            |n| n.to_string()
                        )
                    );
                }
                self.run_limit = n;
            }
            // Feature "takeover": the run checks that the sender holds it.
            Down::RunCommand {
                run_id,
                command_id,
                command,
                by,
            } => {
                let valid = chat_protocol::takeover::is_hand_command_id(&command_id)
                    && !command.is_empty()
                    && command.chars().count() <= chat_protocol::takeover::MAX_HAND_COMMAND_CHARS;
                match self.runs.get(&run_id).filter(|r| !r.done) {
                    Some(r) if valid => {
                        log!(
                            "run {run_id}: command {} of the person holding it",
                            crate::chat_run::safe_word(&command_id)
                        );
                        let _ = r.control.send(RunCtl::Command {
                            id: command_id,
                            command,
                            by,
                        });
                    }
                    _ => warn!(
                        "run {}: command refused",
                        crate::chat_run::safe_word(&run_id)
                    ),
                }
            }
            Down::RunCommandCancel { run_id, command_id } => {
                if let Some(r) = self.runs.get(&run_id).filter(|r| !r.done) {
                    let _ = r.control.send(RunCtl::CommandCancel { id: command_id });
                }
            }
            Down::RunOutputResult(res) => {
                let run_id = res.run_id.clone();
                let output_id = res.output_id.clone();
                let taken = self
                    .runs
                    .get(&run_id)
                    .is_some_and(|r| r.outputs.resolve(res));
                if !taken {
                    log!(
                        "run {}: no chat-run waits for output {}",
                        crate::chat_run::safe_word(&run_id),
                        crate::chat_run::safe_word(&output_id)
                    );
                }
            }
        }
    }

    fn reject(&self, run_id: &str, reason: &str, message: impl Into<String>) {
        self.send_now(&Up::RunReject {
            run_id: run_id.into(),
            reason: reason.into(),
            message: message.into(),
        });
    }

    fn on_assign(&mut self, mut a: RunAssign) {
        let id = a.run_id.clone();
        if !valid_run_id(&id) {
            return self.reject(&id, "invalid", "runId must be 1-64 of [A-Za-z0-9_-]");
        }
        if self.runs.contains_key(&id) {
            return self.send_now(&Up::RunAccept { run_id: id });
        }
        if self.recent_set.contains(&id) {
            return self.reject(&id, "invalid", "run already finished on this machine");
        }
        let Some(rt) = self.cfg.runtimes.get(&a.runtime).cloned() else {
            return self.reject(
                &id,
                "runtime_unavailable",
                format!("no runtime {}", a.runtime),
            );
        };
        if health::which(&rt.command()).is_none() {
            return self.reject(
                &id,
                "runtime_unavailable",
                format!("{} is not installed", rt.command()),
            );
        }
        if self.active_count() >= self.run_limit() {
            return self.reject(&id, "busy", "max_parallel_runs reached");
        }
        let (free, _) = health::run_disk(&self.cfg);
        if free < self.cfg.min_free_gb * (1 << 30) / 2 {
            return self.reject(&id, "disk_low", "free disk below half of min_free_gb");
        }
        if let Some(vm) = &self.cfg.vm {
            // 机 3.7: a VM that could not get its memory would fail after it started.
            let mem = crate::metrics::host_memory();
            let starting =
                u64::from(self.active_count()).saturating_sub(crate::metrics::vms_booted());
            let (_, mem_mib) = vm.size(a.vm);
            if !health::vm_memory_ok(mem.map(|m| m.1), mem.map(|m| m.0), mem_mib, starting) {
                return self.reject(&id, "busy", "not enough free memory for another VM");
            }
        }
        if let Some(repo) = &a.repo
            && let Err(e) = crate::workspace::validate_repo(&self.cfg, repo)
        {
            return self.reject(&id, "invalid", e);
        }
        if a.prompt.is_empty() {
            return self.reject(&id, "invalid", "empty prompt");
        }
        match a.kind.as_deref() {
            None => {}
            Some(crate::run::KIND_ASIDE) if crate::run::aside_capable(&rt.kind) => {}
            Some(crate::run::KIND_ASIDE) => {
                return self.reject(
                    &id,
                    "runtime_unavailable",
                    format!("runtime {} has no read-only mode for side chats", a.runtime),
                );
            }
            // A kind this daemon does not know could need a mode it cannot enforce.
            Some(_) => return self.reject(&id, "invalid", "unknown run kind"),
        }
        // An effort the CLI did not report is not passed: the run goes on with its default.
        if let Some(e) = a.effort.take() {
            let cli = self.clis.iter().find(|c| c.runtime == a.runtime);
            if crate::models::accepts_effort(cli, &e) {
                a.effort = Some(e);
            } else {
                log!(
                    "run {id}: runtime {} did not report effort {}; it runs with its default",
                    crate::chat_run::safe_word(&a.runtime),
                    crate::chat_run::safe_word(&e)
                );
            }
        }
        // Codex with no model set: its configured default may be one this account cannot use.
        if a.model.is_none() && rt.kind == "codex" && rt.model.is_none() {
            let cli = self.clis.iter().find(|c| c.runtime == a.runtime);
            if let Some(m) = crate::models::codex_fallback_model(
                cli,
                crate::models::codex_config_model(&rt).as_deref(),
            ) {
                log!(
                    "run {id}: Codex's default model is not in this account's list; it runs with {}",
                    crate::chat_run::safe_word(&m)
                );
                a.model = Some(m);
            }
        }
        let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
        let outputs = Arc::new(crate::chat_run::Outputs::new(&id));
        let redactor = Arc::new(self.redactor.for_run());
        self.runs.insert(
            id.clone(),
            RunEntry {
                control: ctl_tx,
                next_seq: 1,
                buffer: VecDeque::new(),
                done: false,
                finished: false,
                orphan: false,
                log: None,
                outputs: outputs.clone(),
                redactor: redactor.clone(),
                runtime: Some(a.runtime.clone()),
                cancel_asked: false,
                resume_session: a.resume_session_id.clone(),
            },
        );
        log!("run {id} accepted ({})", a.runtime);
        self.send_now(&Up::RunAccept { run_id: id });
        let (keys, ask_keys) = if a.kind.is_some() {
            (vec![], vec![])
        } else {
            (
                self.keys.env_for(&a.bot_member_id),
                self.keys.ask_for(&a.bot_member_id),
            )
        };
        let gated = self
            .clis
            .iter()
            .any(|c| c.runtime == a.runtime && c.gates == Some(true));
        tokio::spawn(crate::run::supervise(RunCtx {
            gated,
            capabilities: self.capabilities.clone(),
            cfg: self.cfg.clone(),
            token: self.token.clone(),
            assign: a,
            rt,
            control_rx: ctl_rx,
            out: self.run_tx.clone(),
            redactor,
            outputs,
            exec: self.exec.clone(),
            keys,
            ask_keys,
        }));
    }

    fn on_run(&mut self, id: String, msg: RunMsg) {
        let cfg = self.cfg.clone();
        let Some(r) = self.runs.get_mut(&id) else {
            return;
        };
        match msg {
            RunMsg::Finished => {
                r.finished = true;
                r.done = true;
            }
            RunMsg::Frame(mut up) => {
                let seq = r.next_seq;
                r.next_seq += 1;
                let is_delta = matches!(
                    up,
                    Up::RunEvent {
                        event: RunEvent::MessageDelta { .. },
                        ..
                    }
                );
                match &mut up {
                    Up::RunEvent {
                        seq: s,
                        event: RunEvent::Output { output_id, .. },
                        ..
                    } => {
                        *s = seq;
                        r.outputs.sent(output_id, seq);
                    }
                    Up::RunEvent { seq: s, .. } => *s = seq,
                    Up::RunDone(d) => {
                        d.seq = seq;
                        r.done = true;
                        if self.stopping && !r.cancel_asked {
                            interrupted_by_stop(d, r.resume_session.as_deref());
                        }
                        // The status only: the run's error is the CLI's text, and only the
                        // run's own redactor knows every value the run learned.
                        if d.status == "failed" {
                            // Fixed words only (the kind the daemon classified, never the
                            // failure's text).
                            let kind = d.failure.as_ref().map_or(failure_kind::OTHER, |f| &f.kind);
                            warn!(
                                "run {id} done: failed ({}, runtime {}, exit {})",
                                crate::chat_run::safe_word(kind),
                                crate::chat_run::safe_word(r.runtime.as_deref().unwrap_or("-")),
                                d.exit_code.map_or("-".to_string(), |c| c.to_string())
                            );
                        } else {
                            log!("run {id} done: {}", d.status);
                        }
                        if let Some(rt) = &r.runtime {
                            note_sign_in(&self.signed_out, &self.worked, rt, d);
                        }
                    }
                    Up::RunSession(s) => s.seq = seq,
                    _ => {}
                }
                let Some(text) = r.redactor.frame(&up) else {
                    return;
                };
                if r.log.is_none() {
                    r.log = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(crate::workspace::run_dir(&cfg, &id).join("events.jsonl"))
                        .ok();
                }
                if let Some(f) = r.log.as_mut() {
                    let _ = writeln!(f, "{text}");
                }
                if r.orphan {
                    return;
                }
                if self.welcomed
                    && let Some(l) = &self.link
                {
                    let _ = l.send(text.clone());
                }
                r.buffer.push_back((seq, is_delta, text));
                if r.buffer.len() > BUFFER_SOFT_CAP {
                    r.buffer.retain(|(_, d, _)| !d);
                }
            }
        }
        self.gc(&id);
    }

    /// Forget a run once it has finished and the server has every frame.
    fn gc(&mut self, id: &str) {
        let Some(r) = self.runs.get(id) else { return };
        if r.finished && (r.buffer.is_empty() || r.orphan) {
            self.runs.remove(id);
            self.recent.push_back(id.to_string());
            self.recent_set.insert(id.to_string());
            if self.recent.len() > 1000
                && let Some(old) = self.recent.pop_front()
            {
                self.recent_set.remove(&old);
            }
        }
    }

    fn heartbeat(&mut self, hb: Duration) {
        // The machine was asleep since the last tick: the connection it had is dead on the
        // server's side, whatever the socket still says. Connect again now, not after three
        // silent heartbeats or what is left of a long wait between attempts.
        let now = crate::sys::since_boot();
        let between = now.saturating_sub(self.last_beat);
        self.last_beat = now;
        if let Some(asleep) = crate::sys::slept(between, hb, self.cfg.sleep_late()) {
            log!(
                "the machine was asleep for {} s: connecting again",
                asleep.as_secs()
            );
            if self.link.is_some() || self.connecting {
                self.drop_link("the machine was asleep");
            }
            self.backoff_ms = 500;
            self.next_connect = tokio::time::Instant::now();
            return;
        }
        if self.link.is_some() && self.last_rx.elapsed() > hb * 3 {
            self.drop_link("no frames from server");
            return;
        }
        if !self.welcomed {
            return;
        }
        let metrics = self.metrics();
        self.send_now(&Up::Heartbeat {
            at: now_ms(),
            health: health::health(&self.cfg, self.active_count()),
            runs: self.cursors(),
            metrics: Some(metrics),
        });
    }

    /// Feature "accounts": start, finish or cancel a sign-in.
    fn on_account_login(
        &mut self,
        login_id: String,
        runtime: String,
        op: String,
        code: Option<String>,
    ) {
        use crate::accounts::LoginCtl;
        if self.machine_key.is_none() || !crate::proto::valid_run_id(&login_id) {
            return;
        }
        match op.as_str() {
            "start" => {
                let Some(rt) = self.cfg.runtimes.get(&runtime).cloned() else {
                    let _ = self.login_tx.send(crate::proto::LoginStatus {
                        login_id,
                        runtime: runtime.clone(),
                        state: crate::proto::login_phase::FAILED.into(),
                        url: None,
                        user_code: None,
                        account: None,
                        error: Some(format!(
                            "no runtime {}",
                            crate::chat_run::safe_word(&runtime)
                        )),
                    });
                    return;
                };
                // One sign-in per runtime at a time: a new one replaces the old.
                let (tx, rx) = mpsc::unbounded_channel();
                if let Some(old) = self.logins.insert(login_id.clone(), tx) {
                    let _ = old.send(LoginCtl::Cancel);
                }
                log!(
                    "sign-in {} started ({})",
                    login_id,
                    crate::chat_run::safe_word(&runtime)
                );
                tokio::spawn(crate::accounts::run_login(
                    login_id,
                    runtime,
                    rt,
                    rx,
                    self.login_tx.clone(),
                ));
            }
            "code" => {
                if let (Some(tx), Some(code)) = (self.logins.get(&login_id), code) {
                    let _ = tx.send(LoginCtl::Code(code));
                }
            }
            "cancel" => {
                if let Some(tx) = self.logins.remove(&login_id) {
                    let _ = tx.send(LoginCtl::Cancel);
                }
            }
            _ => {}
        }
    }

    /// A sign-in moved on: tell the server; after it ends, read who is signed in and the usage.
    fn on_login_status(&mut self, st: crate::proto::LoginStatus) {
        use crate::proto::login_phase as p;
        let ended = matches!(st.state.as_str(), p::DONE | p::FAILED | p::CANCELLED);
        if ended {
            self.logins.remove(&st.login_id);
            log!("sign-in {} {}", st.login_id, st.state);
        }
        if st.state == p::DONE {
            self.read_accounts();
        }
        // Errors come from the CLI's output: mask them like run frames.
        let st = crate::proto::LoginStatus {
            error: st.error.map(|e| self.redactor.text(&e)),
            ..st
        };
        if self.welcomed {
            self.send_now(&Up::AccountLoginStatus(st));
        }
    }

    /// Feature "accounts": open and keep an API key, then mask its value from now on.
    fn on_secret_set(&mut self, name: &str, sealed: &str, members: Vec<String>, ask: bool) {
        let Some(key) = self.machine_key.clone() else {
            return;
        };
        let safe = crate::chat_run::safe_word(name);
        let value = match key.unseal(sealed) {
            Ok(v) => v,
            Err(e) => return warn!("key {safe}: {e}"),
        };
        match self.keys.set(name, value.clone(), members, ask) {
            Ok(()) => {
                log!("key {safe} saved");
                mask_in_runs(&self.runs, &value);
                self.key_values.push(value);
                self.redactor = Arc::new(crate::redact::Redactor::for_daemon_with(
                    &self.cfg,
                    &self.token,
                    &self.key_values,
                ));
            }
            Err(e) => warn!("key {safe}: {e}"),
        }
    }

    /// Looks at the computer's GitHub sign-in in the background (`metrics.github`).
    fn check_github(&self) {
        let github = self.github.clone();
        tokio::spawn(async move {
            let g = crate::metrics::github(None).await;
            *github.lock().unwrap_or_else(|e| e.into_inner()) = Some(g);
        });
    }

    /// Reads who each CLI is signed in as and the subscription usage, in the background.
    fn read_accounts(&self) {
        if self.machine_key.is_none() {
            return;
        }
        let runtimes: Vec<(String, crate::config::RuntimeConfig)> = self
            .cfg
            .runtimes
            .iter()
            .filter(|(_, rt)| rt.kind == "claude" || rt.kind == "codex")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let (usage, accounts) = (self.usage.clone(), self.accounts.clone());
        let marks = self.signed_out.clone();
        let passthrough = self.cfg.env_passthrough.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let mut found = HashMap::new();
            for (name, rt) in &runtimes {
                found.insert(
                    name.clone(),
                    crate::accounts::sign_in_of(rt, &passthrough).await,
                );
            }
            // Signed in again since a run failed to sign in: the mark goes.
            marks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|name, at| {
                    *at >= started
                        || !matches!(found.get(name), Some(crate::accounts::SignIn::In(_)))
                });
            *accounts.lock().unwrap_or_else(|e| e.into_inner()) = found;
            let u = crate::usage::read_all(runtimes).await;
            *usage.lock().unwrap_or_else(|e| e.into_inner()) = u;
        });
    }

    /// How many runs it takes at once: the app's number (`machine.limits`), else the config's.
    fn run_limit(&self) -> u32 {
        self.run_limit.unwrap_or(self.cfg.max_parallel_runs)
    }

    /// The heartbeat's metrics: VMs from the executor, else the runs this daemon holds.
    fn metrics(&mut self) -> crate::proto::MachineMetrics {
        let vm_slots = self.cfg.vm.as_ref().map(|_| self.run_limit());
        let local: Vec<crate::metrics::LocalRun> = if vm_slots.is_some() {
            vec![]
        } else {
            self.runs
                .iter()
                .filter(|(_, r)| !r.done)
                .map(|(id, _)| crate::metrics::LocalRun {
                    run_id: id.clone(),
                    started_at: crate::workspace::read_meta(&crate::workspace::run_dir(
                        &self.cfg, id,
                    ))
                    .map(|m| m.started_at)
                    .unwrap_or(0),
                })
                .collect()
        };
        let mut m = self.sampler.sample(&self.cfg, vm_slots, &local);
        // Feature "github-host": both on the computer and on a VM host (the server decides
        // whom to show it).
        m.github = self
            .github
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if self.machine_key.is_some() {
            m.secrets = Some(self.keys.infos());
            m.usage = Some(self.usage.lock().unwrap_or_else(|e| e.into_inner()).clone());
            let accounts = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
            let saved = self.keys.infos();
            for l in m.logins.iter_mut().flatten() {
                let kind = self.cfg.runtimes.get(&l.runtime).map(|rt| rt.kind.as_str());
                let key_saved = kind
                    .and_then(crate::metrics::api_key_name)
                    .is_some_and(|k| saved.iter().any(|s| s.name == k));
                crate::metrics::apply_sign_in(l, accounts.get(&l.runtime), key_saved, false);
            }
        }
        // A run that failed to sign in marks its CLI signed out at once (模 3.2).
        let marks = self.signed_out.lock().unwrap_or_else(|e| e.into_inner());
        for l in m.logins.iter_mut().flatten() {
            // The status check (every 10 minutes) clears it sooner; a machine where it cannot
            // run goes back to the credential files after a while.
            if marks
                .get(&l.runtime)
                .is_some_and(|at| at.elapsed() < SIGNED_OUT_MARK)
            {
                crate::metrics::apply_sign_in(l, None, false, true);
            }
        }
        drop(marks);
        let worked = self.worked.lock().unwrap_or_else(|e| e.into_inner());
        for l in m.logins.iter_mut().flatten() {
            crate::metrics::confirm_worked(l, worked.contains(&l.runtime));
        }
        drop(worked);
        // 机 5.4: 最近的问题, redacted with every key this daemon knows now.
        let problems = crate::problems::recent(&self.redactor);
        m.problems = (!problems.is_empty()).then_some(problems);
        m
    }
}

/// How long a run that failed to sign in keeps its CLI reported signed out at most.
const SIGNED_OUT_MARK: Duration = Duration::from_secs(15 * 60);

/// A run of `runtime` ended: one that failed because the CLI is not signed in marks it signed
/// out; one that succeeded shows the CLI works, so the mark goes and its sign-in is certain.
fn note_sign_in(
    marks: &std::sync::Mutex<HashMap<String, Instant>>,
    worked: &std::sync::Mutex<std::collections::HashSet<String>>,
    runtime: &str,
    d: &RunDone,
) {
    let mut m = marks.lock().unwrap_or_else(|e| e.into_inner());
    let mut w = worked.lock().unwrap_or_else(|e| e.into_inner());
    if d.failure
        .as_ref()
        .is_some_and(|f| f.kind == crate::proto::failure_kind::SIGNED_OUT)
    {
        m.insert(runtime.to_string(), Instant::now());
        w.remove(runtime);
    } else if d.status == "succeeded" {
        m.remove(runtime);
        w.insert(runtime.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link_cfg() -> Config {
        Config::parse(
            "server_url = \"https://chat.example\"\ntoken_file = \"/etc/x/token\"\n[runtimes.claude]\nkind = \"claude\"\n",
        )
        .unwrap()
    }

    #[test]
    fn a_closed_link_says_the_servers_code_and_what_to_do() {
        let cfg = link_cfg();
        assert_eq!(closed_reason(None, &cfg), "closed by server");
        assert_eq!(
            closed_reason(Some((4003, "no frames for 90 s")), &cfg),
            "closed by server (code 4003: no frames for 90 s)"
        );
        assert_eq!(
            closed_reason(Some((1006, "")), &cfg),
            "closed by server (code 1006)"
        );
        let replaced = closed_reason(Some((4002, "replaced by a new link")), &cfg);
        assert!(
            replaced.starts_with("closed by server (code 4002: replaced by a new link)"),
            "{replaced}"
        );
        assert!(replaced.contains("another daemon"), "{replaced}");
        let refused = closed_reason(Some((4001, "unauthorized")), &cfg);
        assert!(refused.contains("token_file"), "{refused}");
        assert!(refused.contains("token"), "{refused}");
        // One line, whatever the server sent.
        let odd = closed_reason(Some((4000, "a\nb")), &cfg);
        assert_eq!(odd, "closed by server (code 4000: ab)");
    }

    #[test]
    fn a_refused_connect_names_the_token_file_or_the_server_url() {
        use tokio_tungstenite::tungstenite::{Error, http::Response};
        let cfg = link_cfg();
        let http =
            |s: u16| Error::Http(Box::new(Response::builder().status(s).body(None).unwrap()));
        let refused = connect_error(&http(401), &cfg);
        assert!(
            refused.contains("refused the machine token (HTTP 401)"),
            "{refused}"
        );
        assert!(
            refused.contains(&cfg.token_file.display().to_string()),
            "{refused}"
        );
        let missing = connect_error(&http(404), &cfg);
        assert!(missing.contains("server_url") && missing.contains("https://chat.example"));
        assert_eq!(
            connect_error(&http(502), &cfg),
            "connect: the server answered HTTP 502"
        );
        assert_eq!(
            connect_error(&Error::ConnectionClosed, &cfg),
            format!("connect: {}", Error::ConnectionClosed)
        );
    }

    /// The daemon answers `group.list` and `groupId` itself, so it says it reads other groups.
    #[test]
    fn hello_reports_the_groups_feature() {
        assert!(FEATURES.contains(&feature::GROUPS));
        assert!(crate::chat_run_context::OPS.contains(&crate::chat_run_context::GROUP_LIST));
    }

    #[test]
    fn no_machine_reports_member_homes() {
        for (keyed, vm) in [(false, false), (true, true), (false, true)] {
            let f = hello_features(keyed, vm);
            assert!(!f.iter().any(|x| x == feature::HOMES), "{f:?}");
            assert_eq!(f.iter().any(|x| x == feature::TAKEOVER_ISOLATED), vm);
            assert_eq!(f.iter().any(|x| x == feature::ACCOUNTS), keyed);
        }
    }

    #[test]
    fn hello_capabilities_omits_empty_and_vm_hosts() {
        assert_eq!(hello_capabilities(true, &["sudo".into()]), None);
        assert_eq!(hello_capabilities(false, &[]), None);
        assert_eq!(
            hello_capabilities(false, &["sudo".into(), "docker".into(), "sudo".into()]),
            Some(vec!["docker".into(), "sudo".into()])
        );
    }

    /// A run the daemon's own stop interrupted ends as `daemon restarted`, with the session it
    /// resumed when the CLI reported none; other endings stay as they are.
    #[test]
    fn a_run_interrupted_by_the_stop_ends_as_daemon_restarted() {
        let done = |status: &str, session: Option<&str>| RunDone {
            run_id: "r1".into(),
            seq: 1,
            at: 0,
            status: status.into(),
            exit_code: None,
            result_text: None,
            summary: None,
            error: None,
            session_id: session.map(str::to_string),
            usage: None,
            duration_ms: 0,
            code: None,
            resume_missed: None,
            prs: None,
            failure: None,
        };
        let mut d = done("cancelled", None);
        interrupted_by_stop(&mut d, Some("sess-old"));
        assert_eq!(d.status, "failed");
        assert_eq!(d.error.as_deref(), Some(DAEMON_RESTARTED));
        assert_eq!(d.session_id.as_deref(), Some("sess-old"));
        let mut d = done("cancelled", Some("sess-new"));
        interrupted_by_stop(&mut d, Some("sess-old"));
        assert_eq!(d.session_id.as_deref(), Some("sess-new"));
        let mut d = done("succeeded", None);
        interrupted_by_stop(&mut d, None);
        assert_eq!((d.status.as_str(), d.error), ("succeeded", None));
    }

    #[test]
    fn a_run_that_failed_to_sign_in_marks_its_cli_until_one_succeeds() {
        let marks = std::sync::Mutex::new(HashMap::new());
        let worked = std::sync::Mutex::new(std::collections::HashSet::new());
        let done = |status: &str, kind: Option<&str>| RunDone {
            run_id: "r1".into(),
            seq: 1,
            at: 0,
            status: status.into(),
            exit_code: None,
            result_text: None,
            summary: None,
            error: None,
            session_id: None,
            usage: None,
            duration_ms: 0,
            code: None,
            resume_missed: None,
            prs: None,
            failure: kind.map(crate::proto::RunFailure::new),
        };
        note_sign_in(&marks, &worked, "claude", &done("failed", Some("network")));
        assert!(marks.lock().unwrap().is_empty());
        note_sign_in(
            &marks,
            &worked,
            "claude",
            &done("failed", Some("signed_out")),
        );
        assert!(marks.lock().unwrap().contains_key("claude"));
        // Another runtime's success leaves it.
        note_sign_in(&marks, &worked, "codex", &done("succeeded", None));
        assert!(marks.lock().unwrap().contains_key("claude"));
        assert!(!worked.lock().unwrap().contains("claude"));
        note_sign_in(&marks, &worked, "claude", &done("succeeded", None));
        assert!(marks.lock().unwrap().is_empty());
        // Its sign-in is certain now, until a run fails to sign in again.
        assert!(worked.lock().unwrap().contains("claude"));
        note_sign_in(
            &marks,
            &worked,
            "claude",
            &done("failed", Some("signed_out")),
        );
        assert!(!worked.lock().unwrap().contains("claude"));
    }

    #[test]
    fn a_key_saved_during_a_run_is_masked_in_that_run() {
        let daemon_rules = crate::redact::Redactor::new(vec!["old-key-0123456789".to_string()]);
        let run_redactor = Arc::new(daemon_rules.for_run());
        let (control, _rx) = mpsc::unbounded_channel();
        let mut runs = HashMap::new();
        runs.insert(
            "run-test-1".to_string(),
            RunEntry {
                control,
                next_seq: 1,
                buffer: VecDeque::new(),
                done: false,
                finished: false,
                orphan: false,
                log: None,
                outputs: Arc::default(),
                redactor: run_redactor.clone(),
                runtime: None,
                cancel_asked: false,
                resume_session: None,
            },
        );
        // The clone the run's task holds shares the list with the entry's.
        let in_task = (*run_redactor).clone();
        mask_in_runs(&runs, "new-key-9876543210");
        let out = in_task.text("saw new-key-9876543210 and old-key-0123456789");
        assert!(!out.contains("new-key-9876543210"), "{out}");
        assert!(!out.contains("old-key-0123456789"), "{out}");
    }
}
