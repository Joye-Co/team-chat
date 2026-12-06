//! Gated actions (feature "gates", docs/machine-protocol.md "Gated actions").
//!
//! An AI member runs with every permission. Only the few action kinds the team checked in its
//! settings (合并到 main, 发布到生产, …) need a person, and only at the moment a command would
//! run. `run.assign.gates` lists the kinds with their patterns (regular expressions, matched
//! case-insensitively against each simple command of a shell line). Claude Code runs get a
//! PreToolUse hook (`chat-run gate`, see [`hook_main`]) that sends each command of a shell tool
//! (Bash, PowerShell, Monitor; and each MCP tool call, as `<tool name> <input JSON>`) to the
//! daemon over the run's `chat-run` socket. Codex and ACP agents ask for approval themselves;
//! their runtimes answer each request with the same matching ([`Gates::allows`]).
//! A match sends `approval.request {kind, command}` and the hook waits until `run.approval`
//! comes: approve lets the command run, deny blocks it and the CLI reads why. `scope: "run"`
//! (这件事里都同意) lets later matches of the same kind in the run pass without asking.
//! Everything else passes at once; nothing else is ever stopped.
//!
//! The runtime's own gate sees only the command line as written. A run with gates also gets
//! shims ([`crate::shim`]) first on its `PATH` for the programs the kinds are about: they send
//! `gate.check {via: "shim"}` with the parsed facts of each invocation (for `git push` the remote
//! branches it would really update), so a command inside a script, or a spelling the patterns
//! do not know, still stops. One decision per action: a kind a person approved for the
//! runtime's current command passes its shims without asking again ([`Gates::check`]).

use crate::proto::{RunEvent, RunGate, truncate};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::watch;

/// The `chat-run` op of the hook.
pub const OP: &str = "gate.check";
/// The `chat-run` op of the start-up hook: the CLI runs this run's hooks ([`alive_main`]).
pub const ALIVE_OP: &str = "gate.alive";
/// How long a gated run waits for the CLI's start-up hook before it gives up
/// ([`claude_settings`]). The real CLI runs it within a few seconds of starting.
pub const HOOKS_START: Duration = Duration::from_secs(45);
/// `gate.check` body `via` of a shim ([`crate::shim`]); a check without it is the runtime's own.
pub const VIA_SHIM: &str = "shim";
/// Approval ids of this module start with this.
const PREFIX: &str = "daemon-gate-";
/// Longest command in `approval.request` (the protocol's limit of `command`).
pub const MAX_COMMAND: usize = 4000;
/// Largest hook input read from standard input.
const MAX_HOOK_INPUT: u64 = 1 << 20;
/// How long the hook waits for a person (the run's own deadline ends it sooner). Claude Code
/// kills a hook after its `timeout`, which the settings set to the same.
pub const HOOK_WAIT: Duration = Duration::from_secs(24 * 3600);
/// How long a shim's `gate.check` waits for a person. A shim waits inside the CLI's own command,
/// which the CLI kills after its command timeout (Claude Code's Bash tool: two minutes by
/// default), so it stops sooner and tells the model to run the command again after the person
/// answered; the card stays open and its answer is kept for that retry ([`Gates::check`]).
pub const SHIM_WAIT: Duration = Duration::from_secs(90);
/// How long a shim waits for the daemon's answer: a little more than [`SHIM_WAIT`].
pub const SHIM_CALL_WAIT: Duration = Duration::from_secs(100);

/// Runtime kinds whose runs stop at gated commands. Claude Code: a PreToolUse hook. Codex: the
/// app-server runs with approval policy `untrusted` when the run has gates, so every command
/// that is not a known read-only one comes to the daemon as an approval request, which
/// [`Gates::allows`] answers. ACP: each `session/request_permission` of the agent is answered
/// the same way.
pub fn enforced_by(kind: &str) -> bool {
    matches!(kind, "claude" | "codex" | "antigravity" | "acp")
}

/// The oldest Claude Code whose runs are gated on Windows: the version the Windows tests run
/// against (CI installs exactly this one). `onFailure: "block"` for command hooks came with
/// 2.1.295 and the `args` form the hook uses there with 2.1.139 (see [`claude_settings`]): an
/// older CLI lets a command through when the hook cannot start, and what lies between was
/// never seen on Windows.
pub const WINDOWS_MIN_CLAUDE: [u32; 3] = [2, 1, 322];

/// Whether runs of this CLI stop at gated commands (`CliInfo.gates`): `version` is the first
/// line of its `--version`. Codex: always (the daemon answers its approval requests). ACP
/// agents: only when `asks` (daemon.toml `asks_permission`): an agent that never sends
/// `session/request_permission` (OpenCode by default, any agent set to allow everything) is not
/// stopped, so the server keeps the rules in its prompt. Claude Code on Unix: always. Claude Code on Windows: one of at least
/// [`WINDOWS_MIN_CLAUDE`]; one that is older, or that does not say its version, is not
/// reported as gated, and the server keeps the rules in the prompt for it.
pub fn reported_for(kind: &str, version: Option<&str>, asks: bool) -> bool {
    enforced_by(kind)
        && (kind != "acp" || asks)
        && (kind != "claude" || !cfg!(windows) || version.is_some_and(windows_can_gate))
}

/// True for the `--version` line of a Claude Code that is new enough for [`reported_for`]
/// (`2.1.322 (Claude Code)`).
fn windows_can_gate(version: &str) -> bool {
    let mut parts = version
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|p| p.parse::<u32>().ok());
    let mut v = [0u32; 3];
    for slot in &mut v {
        match parts.next() {
            Some(Some(n)) => *slot = n,
            _ => return false,
        }
    }
    v >= WINDOWS_MIN_CLAUDE
}

/// The 设置 name of a kind, for the approval title (the server shows its own).
fn label(kind: &str) -> String {
    match kind {
        "mergeMain" => "合并到 main".into(),
        "deployProd" => "发布到生产".into(),
        "prodConfig" => "改生产环境配置".into(),
        "deleteData" => "删除数据或文件".into(),
        "externalPublish" => "对外发布".into(),
        other => other.to_string(),
    }
}

/// The English name of a kind, for what the CLI reads.
fn action(kind: &str) -> String {
    match kind {
        "mergeMain" => "merging into the main branch".into(),
        "deployProd" => "deploying to production".into(),
        "prodConfig" => "changing production configuration or secrets".into(),
        "deleteData" => "deleting data".into(),
        "externalPublish" => "publishing outside the team".into(),
        other => other.to_string(),
    }
}

/// The simple commands of a shell line: split at newlines, `;`, `&&`, `||` and `|`, with
/// runs of whitespace made one space. A pattern then cannot span two commands. A separator
/// inside a quoted argument that is data ([`Part`]) does not split.
pub fn commands(line: &str) -> Vec<String> {
    parts(line).into_iter().map(|p| p.text).collect()
}

/// A simple command with the bytes that are data, not code: the inside of a quoted argument
/// that holds whitespace (`chat-run report --text "git push origin main 被拒绝了"`, a commit
/// message), which the shell passes to the program as one argument and never runs. A pattern
/// match that starts there is no match: the gates decide on the program run and its arguments,
/// not on text an argument mentions. A quoted argument stays code when it is in the program
/// word, the script after a `-c` / `-lc` / `-Command` / `/c` flag, an argument of `eval`, or a
/// double-quoted one with a command substitution (`$(…)`, `` `…` ``) in it.
#[derive(Debug, Clone, Default, PartialEq)]
struct Part {
    text: String,
    /// One flag for each byte of `text`.
    data: Vec<bool>,
}

impl Part {
    fn push(&mut self, c: char, data: bool) {
        self.text.push(c);
        self.data.extend(std::iter::repeat_n(data, c.len_utf8()));
    }

    /// The pattern matches somewhere that starts outside data.
    fn hit(&self, p: &Regex) -> bool {
        let mut pos = 0;
        while pos <= self.text.len() {
            let Some(m) = p.find_at(&self.text, pos) else {
                return false;
            };
            if !self.data.get(m.start()).copied().unwrap_or(false) {
                return true;
            }
            // The next match that could count starts after this run of data.
            pos = (m.start()..self.text.len())
                .find(|&i| !self.data[i])
                .unwrap_or(self.text.len() + 1);
        }
        false
    }

    /// The command as its plain words ([`plain_command`]), its data kept.
    fn plain(&self) -> Part {
        let c = self.text.trim_start();
        let off = self.text.len() - c.len();
        let quoted = c.chars().next().filter(|q| matches!(q, '"' | '\''));
        let (program, rest) = match quoted {
            Some(q) => match c[1..].find(q) {
                Some(i) => (&c[1..1 + i], 2 + i),
                None => (&c[1..], c.len()),
            },
            None => match c.find(' ') {
                Some(i) => (&c[..i], i),
                None => (c, c.len()),
            },
        };
        let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
        let lower = base.to_ascii_lowercase();
        let stem = [".exe", ".cmd", ".bat", ".com", ".ps1"]
            .iter()
            .find(|e| lower.len() > e.len() && lower.ends_with(**e))
            .map_or(base, |e| &base[..base.len() - e.len()]);
        let mut chars: Vec<(char, bool)> = stem.chars().map(|ch| (ch, false)).collect();
        for (i, ch) in c[rest..].char_indices() {
            if !matches!(ch, '"' | '\'') {
                chars.push((ch, self.data[off + rest + i]));
            }
        }
        // Runs of whitespace as one space, none at the ends.
        let mut out = Part::default();
        let mut space: Option<bool> = None;
        for (ch, data) in chars {
            if ch.is_whitespace() {
                space = Some(space.unwrap_or(true) && data);
            } else {
                if let Some(d) = space.take().filter(|_| !out.text.is_empty()) {
                    out.push(' ', d && data);
                }
                out.push(ch, data);
            }
        }
        out
    }
}

/// The simple commands of a shell line ([`commands`]) with their data ([`Part`]).
fn parts(line: &str) -> Vec<Part> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = vec![];
    let mut cur = Part::default();
    // The words of the current command so far, quotes left out.
    let mut words: Vec<String> = vec![];
    let mut word = String::new();
    let mut space = false;
    // Where the quoted code arguments we are inside end.
    let mut code_ends: Vec<usize> = vec![];
    // Inside a `#` comment: its quotes (`# it's done`) open nothing.
    let mut comment = false;
    // The line feeds what it prints to a shell (`echo "…" | sh`): every argument may be code.
    let piped = PIPED_TO_SHELL.is_match(line);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // A quote opens an argument only where a word starts: `it's` is a letter, not a quote.
        let word_start = i == 0
            || chars[i - 1].is_whitespace()
            || matches!(chars[i - 1], '=' | ';' | '|' | '&' | '(' | '<' | '>' | '$');
        if code_ends.last() == Some(&i) {
            code_ends.pop();
            comment = false;
        } else if comment {
            comment = c != '\n';
        } else if c == '#' && word.is_empty() && word_start {
            comment = true;
        } else if matches!(c, '"' | '\'') && word_start {
            let limit = code_ends.last().copied().unwrap_or(chars.len());
            if let Some(close) = closing(&chars, i, limit) {
                let inner: String = chars[i + 1..close].iter().collect();
                // A span over several lines is data only as the value of a flag (`-m`, `--body`,
                // `--text=`): elsewhere it may be a stray quote that runs over real commands.
                let lines_of_data = !inner.contains('\n')
                    || !word.is_empty()
                    || words.last().is_some_and(|w| w.starts_with('-'));
                let code = piped
                    || !lines_of_data
                    || words.is_empty()
                    || words.last().is_some_and(|w| opens_script(&words, w))
                    || plain_command(&words[0]).eq_ignore_ascii_case("eval")
                    || (c == '"' && (inner.contains("$(") || inner.contains('`')));
                if !code && inner.chars().any(char::is_whitespace) {
                    if space {
                        cur.push(' ', false);
                        space = false;
                    }
                    for &ch in &chars[i..=close] {
                        cur.push(ch, true);
                    }
                    word.push_str(&inner);
                    i = close + 1;
                    continue;
                }
                code_ends.push(close);
            }
        }
        if matches!(c, '\n' | ';' | '|' | '&') {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if !cur.text.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            words.clear();
            space = false;
        } else if c.is_whitespace() {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            space = !cur.text.is_empty();
        } else {
            if space {
                cur.push(' ', false);
                space = false;
            }
            cur.push(c, false);
            if !matches!(c, '"' | '\'') {
                word.push(c);
            }
        }
        i += 1;
    }
    if !cur.text.is_empty() {
        out.push(cur);
    }
    out
}

/// The index of the quote that closes the one at `open`, before `limit`. Inside `"…"` a `\`
/// escapes the next character.
fn closing(chars: &[char], open: usize, limit: usize) -> Option<usize> {
    let q = chars[open];
    let mut j = open + 1;
    while j < limit {
        match chars[j] {
            '\\' if q == '"' => j += 2,
            ch if ch == q => return Some(j),
            _ => j += 1,
        }
    }
    None
}

/// A simple command as its plain words, for the patterns to match besides the command as
/// written: the program without its folder, quotes and program extension, and the arguments
/// without quotes. So `"C:\Program Files\GitHub CLI\gh.exe" pr merge 5`, `gh.exe pr merge 5`
/// and `'gh' pr merge 5` are all `gh pr merge 5`, and `git push origin "main"` is
/// `git push origin main`. A pattern written for the plain command (the server's defaults, a
/// team's own) then holds for every spelling a shell accepts, on Windows and on Unix.
pub fn plain_command(command: &str) -> String {
    let mut p = Part::default();
    for ch in command.chars() {
        p.push(ch, false);
    }
    p.plain().text
}

/// The script of a shell wrapper the way Codex reports a command (`/bin/zsh -lc 'git push
/// origin main'`, `bash -c "…"`, `powershell.exe -NoProfile -Command '…'`): the last word, when
/// it follows `-c`, `-lc` or `-Command` and only flags come between the shell and that one,
/// unquoted as a POSIX shell reads it. Any other command comes back as it is.
pub fn shell_script(command: &str) -> String {
    match shell_words(command).as_deref() {
        Some([shell, flags @ .., flag, script])
            if is_shell(shell)
                && is_script_flag(flag)
                && flags
                    .iter()
                    .all(|f| f.starts_with('-') || f.starts_with('/')) =>
        {
            script.clone()
        }
        _ => command.to_string(),
    }
}

fn is_shell(program: &str) -> bool {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base.to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(
        base,
        "sh" | "bash" | "zsh" | "dash" | "fish" | "pwsh" | "powershell" | "cmd"
    )
}

/// The flag before a shell's script: `-c`, `/c`, `-Command`, or a cluster of short flags that
/// ends in `c` (`-lc`, `-ec`, `-euxc`).
fn is_script_flag(flag: &str) -> bool {
    let f = flag.to_ascii_lowercase();
    matches!(f.as_str(), "-command" | "/c")
        || f.strip_prefix('-').is_some_and(|rest| {
            rest.ends_with('c') && rest.chars().all(|ch| ch.is_ascii_alphabetic())
        })
}

/// Programs that run code given as an argument (`node -e '…'`, `python -c '…'`).
fn is_interpreter(program: &str) -> bool {
    let base = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let base = base.to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    let base = base.trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == '.');
    matches!(
        base,
        "node" | "nodejs" | "perl" | "ruby" | "python" | "osascript" | "deno" | "bun" | "php"
    )
}

/// The argument after `flag` is code: a script flag of a shell, or the code flag of an
/// interpreter, in the command whose words so far are `words`. The flags `-c`, `-lc`, `-ic`,
/// `-Command` and `/c` count after any program (a wrapper such as `sudo` or `env` may come
/// first); clusters (`-ec`) after a shell; `-e`, `-pe`, `-E`, `--eval`, `-p`, `-r` and
/// `eval` after an interpreter.
fn opens_script(words: &[String], flag: &str) -> bool {
    let f = flag.to_ascii_lowercase();
    matches!(f.as_str(), "-c" | "-lc" | "-ic" | "-command" | "/c")
        || (is_script_flag(flag) && words.iter().any(|w| is_shell(w)))
        || ((matches!(flag, "--eval" | "--print" | "-p" | "-r" | "eval")
            || flag.strip_prefix('-').is_some_and(|rest| {
                rest.ends_with(['e', 'E', 'c']) && rest.chars().all(|ch| ch.is_ascii_alphabetic())
            }))
            && words.iter().any(|w| is_interpreter(w)))
}

/// A pipe into a shell or an interpreter: what the line prints there runs.
static PIPED_TO_SHELL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(
        r"(?i)\|\s*(?:sudo\s+|env\s+)?(?:\S*[/\\])?(?:(?:ba|z|da|k|fi)?sh|pwsh|powershell|cmd|python[0-9.]*|node|perl|ruby|osascript)(?:\.exe)?(?:\s|$)",
    )
    .expect("pipe pattern")
});

/// POSIX shell words: `'…'` literal, `"…"` with `\` before `"`, `\`, `$` and `` ` ``, and a
/// bare `\` that escapes the next character. None when a quote is not closed.
pub(crate) fn shell_words(line: &str) -> Option<Vec<String>> {
    let mut words = vec![];
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        ch => cur.push(ch),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.peek() {
                            Some(&n) if matches!(n, '"' | '\\' | '$' | '`') => {
                                cur.push(n);
                                chars.next();
                            }
                            _ => cur.push('\\'),
                        },
                        ch => cur.push(ch),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Some(words)
}

struct Kind {
    name: String,
    patterns: Vec<Regex>,
}

/// The approval that waits for a person.
struct Pending {
    id: String,
    kind: String,
    /// The command as checked: a shim's retry of it waits for this card again.
    command: String,
    /// A shim asked: it may stop waiting before the answer comes.
    shim: bool,
    /// The answer, for every check that waits for this card.
    tx: watch::Sender<Option<bool>>,
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    /// Answers that came after the shim that asked had stopped waiting: (kind, command,
    /// approve). The shim's retry of that command takes it instead of asking again.
    answered: Vec<(String, String, bool)>,
    /// Kinds a person approved for the whole run (这件事里都同意).
    approved: HashSet<String>,
    /// Kinds a person approved for the runtime's current command: its shims pass them without
    /// asking again. Cleared when the runtime starts its next command.
    granted: HashSet<String>,
    /// Counts the runtime's commands: an approval that comes after the next command started
    /// grants nothing.
    command: u64,
    next: u64,
}

/// The gated kinds of one run.
pub struct Gates {
    kinds: Vec<Kind>,
    state: Mutex<State>,
    /// How long a shim's check waits ([`SHIM_WAIT`]).
    shim_wait: Duration,
    /// One approval at a time (the server keeps one open approval per run): a second gated
    /// command waits here until the first one is answered.
    asking: tokio::sync::Mutex<()>,
    /// True once the CLI ran the run's start-up hook: its hooks are on.
    alive: tokio::sync::watch::Sender<bool>,
    /// How long a gated run waits for that hook ([`HOOKS_START`]).
    hooks_start: Duration,
}

impl std::fmt::Debug for Gates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gates")
            .field("kinds", &self.kinds())
            .finish()
    }
}

impl Gates {
    /// Compiles the assignment's gates. A pattern that does not compile is left out and logged;
    /// a kind left with no pattern is dropped.
    pub fn new(gates: &[RunGate]) -> Gates {
        let mut kinds = vec![];
        let mut seen = HashMap::new();
        for g in gates {
            let mut patterns = vec![];
            for p in &g.patterns {
                match RegexBuilder::new(p)
                    .case_insensitive(true)
                    .size_limit(1 << 20)
                    .build()
                {
                    Ok(r) => patterns.push(r),
                    Err(e) => eprintln!(
                        "{} gate {}: pattern left out: {}",
                        crate::proto::now_ms(),
                        crate::chat_run::safe_word(&g.kind),
                        truncate(&e.to_string(), 200)
                    ),
                }
            }
            if patterns.is_empty() {
                continue;
            }
            // The same kind twice: one entry with both lists.
            match seen.get(&g.kind) {
                Some(&i) => {
                    let k: &mut Kind = &mut kinds[i];
                    k.patterns.extend(patterns);
                }
                None => {
                    seen.insert(g.kind.clone(), kinds.len());
                    kinds.push(Kind {
                        name: g.kind.clone(),
                        patterns,
                    });
                }
            }
        }
        Gates {
            kinds,
            state: Mutex::default(),
            shim_wait: SHIM_WAIT,
            asking: tokio::sync::Mutex::new(()),
            alive: tokio::sync::watch::channel(false).0,
            hooks_start: HOOKS_START,
        }
    }

    /// With the wait for the start-up hook `wait` instead of [`HOOKS_START`] (tests).
    pub fn with_hooks_start(mut self, wait: Duration) -> Gates {
        self.hooks_start = wait;
        self
    }

    /// How long a gated run waits for the CLI's start-up hook.
    pub fn hooks_start(&self) -> Duration {
        self.hooks_start
    }

    /// With shim checks waiting `wait` instead of [`SHIM_WAIT`].
    #[cfg(test)]
    pub(crate) fn with_shim_wait(mut self, wait: Duration) -> Gates {
        self.shim_wait = wait;
        self
    }

    /// The CLI ran the run's start-up hook ([`ALIVE_OP`]).
    pub fn mark_alive(&self) {
        self.alive.send_replace(true);
    }

    /// Becomes true when the CLI has run the run's start-up hook.
    pub fn alive(&self) -> tokio::sync::watch::Receiver<bool> {
        self.alive.subscribe()
    }

    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// The kind names, in assignment order.
    pub fn kinds(&self) -> Vec<&str> {
        self.kinds.iter().map(|k| k.name.as_str()).collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The runtime's own gate saw its next command (a hook call, a Codex or ACP approval
    /// request, matched or not): what was approved for the command before no longer holds for
    /// shims. Returns [`matches`](Self::matches) of `line`.
    pub fn next_command(&self, line: &str) -> Option<&str> {
        let mut st = self.lock();
        st.granted.clear();
        st.command += 1;
        drop(st);
        self.matches(line)
    }

    /// The first kind whose pattern matches one of the line's commands, as written or as its
    /// plain words ([`plain_command`]).
    /// A match that starts inside a quoted argument that is data ([`Part`]) does not count. An
    /// MCP tool call's input is JSON, not shell words: all of it counts.
    pub fn matches(&self, line: &str) -> Option<&str> {
        let mcp = line.trim_start().starts_with("mcp__");
        let cmds: Vec<Part> = parts(line)
            .into_iter()
            .flat_map(|mut c| {
                if mcp {
                    c.data.iter_mut().for_each(|d| *d = false);
                }
                let plain = c.plain();
                if plain == c { vec![c] } else { vec![c, plain] }
            })
            .collect();
        self.kinds
            .iter()
            .find(|k| cmds.iter().any(|c| k.patterns.iter().any(|p| c.hit(p))))
            .map(|k| k.name.as_str())
    }

    /// An approval of this module waits for an answer.
    pub fn waiting(&self) -> bool {
        self.lock().pending.is_some()
    }

    /// The approval id is one this module made.
    pub fn owns(&self, approval_id: &str) -> bool {
        approval_id.starts_with(PREFIX)
    }

    /// Answers `gate.check` (`{tool, command, via?}`): `{ok, result: {decision, kind?}}`. A
    /// match waits for `run.approval`; `emit` sends the `approval.request`. Without `via` the
    /// check is the runtime's own (the hook, a Codex or ACP request): it starts a new command
    /// ([`next_command`](Self::next_command)), and an approval holds for that command's shims.
    /// With `via: "shim"` a kind approved for the current command (or the run) passes at once.
    pub async fn check(&self, body: &Value, emit: &(dyn Fn(RunEvent) + Send + Sync)) -> Value {
        let Some(command) = body["command"].as_str() else {
            return json!({ "ok": false, "error": { "code": "invalid", "message": "command is required" } });
        };
        let shim = body["via"] == VIA_SHIM;
        let kind = if shim {
            self.matches(command)
        } else {
            self.next_command(command)
        };
        let Some(kind) = kind.map(str::to_string) else {
            return allow(None);
        };
        let command_n = self.lock().command;
        // A shim waits inside the CLI's command: it stops before the CLI's timeout, and the
        // card stays open for its retry.
        let deadline = shim.then(|| tokio::time::Instant::now() + self.shim_wait);
        let until = |d: Option<tokio::time::Instant>| async move {
            match d {
                Some(d) => tokio::time::sleep_until(d).await,
                None => std::future::pending().await,
            }
        };
        // One question at a time; a 这件事里都同意 given meanwhile lets this one pass.
        let _turn = tokio::select! {
            t = self.asking.lock() => t,
            _ = until(deadline) => return waiting(&kind),
        };
        let mut rx = loop {
            // The card to wait for (Ok), or another command's card that comes first (Err).
            let next = {
                let mut st = self.lock();
                if st.approved.contains(&kind) || (shim && st.granted.contains(&kind)) {
                    return allow(Some(&kind));
                }
                if shim
                    && let Some(i) = st
                        .answered
                        .iter()
                        .position(|(k, c, _)| *k == kind && c == command)
                {
                    let (.., yes) = st.answered.remove(i);
                    return if yes {
                        allow(Some(&kind))
                    } else {
                        deny(&kind, "a person declined it")
                    };
                }
                match &st.pending {
                    // The card of a shim that stopped waiting: its retry waits for it again.
                    Some(p) if shim && p.kind == kind && p.command == command => {
                        Ok(p.tx.subscribe())
                    }
                    // Another command's card is still open: its answer comes first.
                    Some(p) => Err(p.tx.subscribe()),
                    None => {
                        st.next += 1;
                        let id = format!("{PREFIX}{}", st.next);
                        let (tx, rx) = watch::channel(None);
                        st.pending = Some(Pending {
                            id: id.clone(),
                            kind: kind.clone(),
                            command: command.to_string(),
                            shim,
                            tx,
                        });
                        drop(st);
                        let cmd = truncate(command, MAX_COMMAND - 100);
                        emit(RunEvent::ApprovalRequest {
                            approval_id: id,
                            item_id: None,
                            title: label(&kind),
                            detail: Some(cmd.clone()),
                            kind: Some(kind.clone()),
                            command: Some(cmd),
                        });
                        Ok(rx)
                    }
                }
            };
            match next {
                Ok(rx) => break rx,
                Err(mut other) => tokio::select! {
                    _ = other.wait_for(Option::is_some) => {}
                    _ = until(deadline) => return waiting(&kind),
                },
            }
        };
        let answer = tokio::select! {
            a = rx.wait_for(Option::is_some) => a.ok().and_then(|a| *a),
            _ = until(deadline) => return waiting(&kind),
        };
        if shim && answer.is_some() {
            let mut st = self.lock();
            if let Some(i) = st
                .answered
                .iter()
                .position(|(k, c, _)| *k == kind && c == command)
            {
                st.answered.remove(i);
            }
        }
        match answer {
            Some(true) => {
                let mut st = self.lock();
                if st.command == command_n {
                    st.granted.insert(kind.clone());
                }
                drop(st);
                allow(Some(&kind))
            }
            Some(false) => deny(&kind, "a person declined it"),
            None => deny(&kind, "the run ended before a person answered"),
        }
    }

    /// Whether the CLI may run `command` (a runtime's own approval request): true at once when
    /// no kind matches; else as [`check`](Self::check), which asks a person and waits.
    pub async fn allows(&self, command: &str, emit: &(dyn Fn(RunEvent) + Send + Sync)) -> bool {
        if self.next_command(command).is_none() {
            return true;
        }
        self.check(&json!({ "command": command }), emit).await["result"]["decision"] == "allow"
    }

    /// A `run.approval` for this module: wakes the waiting hook and returns `approval.resolved`.
    /// `all` (scope "run") lets later matches of the same kind pass. None when it is not the
    /// approval that waits.
    pub fn answer(&self, approval_id: &str, approve: bool, all: bool) -> Option<RunEvent> {
        if !self.owns(approval_id) {
            return None;
        }
        let mut st = self.lock();
        if st.pending.as_ref().map(|p| p.id.as_str()) != Some(approval_id) {
            return None;
        }
        let p = st.pending.take()?;
        // A shim asked, and may have stopped waiting: keep the answer for its retry of the
        // same command (a shim that still waits takes it back, [`check`](Self::check)).
        if p.shim {
            st.answered
                .retain(|(k, c, _)| !(*k == p.kind && *c == p.command));
            st.answered
                .push((p.kind.clone(), p.command.clone(), approve));
        }
        if approve && all {
            st.approved.insert(p.kind.clone());
        }
        drop(st);
        let _ = p.tx.send(Some(approve));
        Some(RunEvent::ApprovalResolved {
            approval_id: approval_id.to_string(),
            decision: if approve { "approve" } else { "deny" }.into(),
        })
    }

    /// The line the CLI gets in its system prompt when the run has gates.
    pub fn note(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            let what: Vec<String> = self.kinds.iter().map(|k| action(&k.name)).collect();
            format!(
                "Team rule: commands for {} need a person's approval. When you run one, the \
machine asks the approver itself: do not ask for it in the topic. The command ends in one of \
three ways, and you are told which. Approved: it runs. Declined: it does not run; never run it \
again or work around it, do the rest another way or say in your answer what is left for a \
person. Still waiting (no answer after about {} seconds): it did not run yet; go on with other \
work and run the very same command again later, it then runs without a new question once it is \
approved. Do not end the run as done while it still waits: say so with `chat-run report --state \
waiting --text <one line>`.",
                what.join(", "),
                SHIM_WAIT.as_secs()
            )
        })
    }
}

fn allow(kind: Option<&str>) -> Value {
    let mut r = json!({ "decision": "allow" });
    if let Some(k) = kind {
        r["kind"] = json!(k);
    }
    json!({ "ok": true, "result": r })
}

/// A shim's check that stopped waiting before a person answered: the command does not run now,
/// and the model runs it again later (the answer is kept for that retry).
fn waiting(kind: &str) -> Value {
    json!({ "ok": true, "result": { "decision": "deny", "kind": kind, "waiting": true, "reason": format!(
        "This command needs a person's approval ({}) and is waiting for their answer in the \
topic, so it did not run yet. Do not work around it: go on with other work, then run the same \
command again after a while; it runs once they approve, without asking them again.",
        action(kind)
    ) } })
}

fn deny(kind: &str, why: &str) -> Value {
    json!({ "ok": true, "result": { "decision": "deny", "kind": kind, "reason": format!(
        "This command needs a person's approval ({}) and {why}. Do not run it again or work \
around it; do the rest another way, or say in your answer what is left for a person.",
        action(kind)
    ) } })
}

/// The Claude Code tools that run a shell line (their input has it as `command`). `PowerShell`
/// is the shell tool on Windows without Git Bash (and anywhere it is turned on); `Monitor`
/// runs a command and watches its output.
pub const SHELL_TOOLS: &[&str] = &["Bash", "PowerShell", "Monitor"];

/// What the hook checks: the command of a shell tool, or an MCP tool call as
/// `<tool> <input JSON>`. Supports both Claude Code (`tool_name`/`tool_input`) and Antigravity
/// (`toolCall.name`/`toolCall.args`) hook payloads. None for other tools (they pass).
pub fn hook_command(input: &Value) -> Option<String> {
    if let Some(tc) = input.get("toolCall") {
        let name = tc["name"].as_str()?;
        let args = &tc["args"];
        if name == "run_command" {
            return args["CommandLine"].as_str().map(str::to_string);
        }
        if name == "call_mcp_tool" {
            let server = args["ServerName"].as_str().unwrap_or_default();
            let tool = args["ToolName"].as_str().unwrap_or_default();
            return (!server.is_empty() || !tool.is_empty())
                .then(|| format!("mcp__{server}__{tool} {}", args["Arguments"]));
        }
        if name.starts_with("mcp_") {
            return Some(format!("{name} {args}"));
        }
        return None;
    }
    let tool = input["tool_name"].as_str()?;
    if SHELL_TOOLS.contains(&tool) {
        return input["tool_input"]["command"].as_str().map(str::to_string);
    }
    tool.starts_with("mcp__")
        .then(|| format!("{tool} {}", input["tool_input"]))
}

/// Antigravity PreToolUse hook output (`decision`: `"allow"` or `"deny"`).
pub fn antigravity_hook_output(answer: &Value) -> Option<Value> {
    let r = &answer["result"];
    if answer["ok"] != json!(true) {
        return None;
    }
    if r["decision"] == "deny" {
        Some(json!({
            "decision": "deny",
            "reason": r["reason"].as_str().unwrap_or("a person declined this command"),
        }))
    } else {
        Some(json!({ "decision": "allow" }))
    }
}

/// Antigravity PreToolUse fail-closed output when the daemon cannot be reached.
pub fn antigravity_hook_failure(why: &str, closed: bool) -> Option<Value> {
    closed.then(|| {
        json!({
            "decision": "deny",
            "reason": format!(
                concat!(
                    "this command did not run: the machine could not check whether it needs a ",
                    "person's approval ({}). Wait a few seconds, then run the same command again."
                ),
                why
            ),
        })
    })
}

/// The hook's output for a `gate.check` answer: the PreToolUse deny decision, or None (no
/// output: the tool runs as it would without the hook).
pub fn hook_output(answer: &Value) -> Option<Value> {
    let r = &answer["result"];
    (answer["ok"] == json!(true) && r["decision"] == "deny").then(|| {
        json!({ "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": r["reason"].as_str().unwrap_or("a person declined this command"),
        } })
    })
}

/// What the hook prints when it could not ask the daemon (`why`). Closed: the deny decision,
/// so a command nobody could be asked about does not run, with a reason that tells the CLI to
/// try again shortly (the daemon may be restarting). Open: nothing, so the tool runs.
pub fn hook_failure(why: &str, closed: bool) -> Option<Value> {
    closed.then(|| {
        json!({ "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": format!(
                "this command did not run: the machine could not check whether it needs a \
person's approval ({why}). Wait a few seconds, then run the same command again."
            ),
        } })
    })
}

/// Whether the hook refuses a command when it cannot ask the daemon: yes, on every system. A
/// failure (the daemon restarting, the socket gone) must not let a gated command through.
fn fails_closed() -> bool {
    true
}

/// The hook's answer to one hook input, as (standard output, standard error): asks the daemon
/// through `ask` (None: not inside a run).
fn hook_answer(
    input: &[u8],
    closed: bool,
    ask: Option<&dyn Fn(Value) -> Result<Value, String>>,
) -> (Option<Value>, Option<String>) {
    let input: Value = match serde_json::from_slice(input) {
        Ok(v) => v,
        Err(e) => {
            let why = format!("the hook input is not JSON: {e}");
            return (hook_failure(&why, closed), Some(why));
        }
    };
    let is_agy = input.get("toolCall").is_some();
    let failed = |why: String| {
        let out = if is_agy {
            antigravity_hook_failure(&why, closed)
        } else {
            hook_failure(&why, closed)
        };
        (out, Some(why))
    };
    let Some(command) = hook_command(&input) else {
        return if is_agy {
            (Some(json!({ "decision": "allow" })), None)
        } else {
            (None, None)
        };
    };
    let Some(ask) = ask else {
        return failed("not inside a run".into());
    };
    let tool = if is_agy {
        input["toolCall"]["name"].as_str().unwrap_or_default()
    } else {
        input["tool_name"].as_str().unwrap_or_default()
    };
    match ask(json!({ "tool": tool, "command": command })) {
        Ok(answer) => {
            if is_agy {
                match antigravity_hook_output(&answer) {
                    Some(out) => (Some(out), None),
                    None => failed(answer["error"].to_string()),
                }
            } else {
                match hook_output(&answer) {
                    Some(out) => (Some(out), None),
                    None if answer["ok"] != json!(true) => failed(answer["error"].to_string()),
                    None => (None, None),
                }
            }
        }
        Err(e) => failed(e),
    }
}

/// `chat-run gate`: Claude Code's PreToolUse hook. Reads the hook input on standard input, asks
/// the daemon, prints the deny decision when a person declined, and exits 0. When the daemon
/// cannot be asked, the reason goes to standard error and the command is refused with a reason
/// that tells the CLI to try again shortly ([`hook_failure`]).
pub fn hook_main() -> i32 {
    let closed = fails_closed();
    let mut buf = Vec::new();
    if let Err(e) = std::io::stdin().take(MAX_HOOK_INPUT).read_to_end(&mut buf) {
        let why = format!("cannot read the hook input: {e}");
        if let Some(out) = hook_failure(&why, closed) {
            println!("{out}");
        }
        eprintln!("chat-run gate: {why}");
        return 0;
    }
    let socket = std::env::var_os(crate::chat_run::ENV_SOCKET).filter(|s| !s.is_empty());
    let call = |body: Value| {
        let socket = socket.as_deref().unwrap_or_default();
        crate::chat_run::call(std::path::Path::new(socket), OP, body, HOOK_WAIT)
    };
    let ask: Option<&dyn Fn(Value) -> Result<Value, String>> =
        if socket.is_some() { Some(&call) } else { None };
    let (out, err) = hook_answer(&buf, closed, ask);
    if let Some(out) = out {
        println!("{out}");
    }
    if let Some(err) = err {
        eprintln!("chat-run gate: {err}");
    }
    0
}

/// `chat-run gate-alive`: the run's SessionStart hook. Tells the daemon that this CLI runs the
/// run's hooks; the daemon gives a gated run its prompt only after that. Always exits 0 and
/// prints nothing (what a SessionStart hook prints goes into the conversation).
pub fn alive_main() -> i32 {
    if let Some(socket) = std::env::var_os(crate::chat_run::ENV_SOCKET).filter(|s| !s.is_empty())
        && let Err(e) = crate::chat_run::call(
            std::path::Path::new(&socket),
            ALIVE_OP,
            json!({}),
            Duration::from_secs(20),
        )
    {
        eprintln!("chat-run gate-alive: {e}");
    }
    0
}

/// The run's Claude Code settings that install the hook (`--settings`): `chat_run` is the
/// run's `chat-run` link.
///
/// Hooks can be turned off outside the run: `disableAllHooks` in the user's or the project's
/// settings, or managed settings that allow only managed hooks. The run's settings say
/// `disableAllHooks: false`, which wins over the user's and the project's files (`--settings`
/// ranks above them). Managed settings rank above the run's, so the settings also install a
/// SessionStart hook (`chat-run gate-alive`): the CLI runs it when it starts, before it takes
/// any input, and the daemon gives a gated run its prompt only after it has run
/// ([`HOOKS_START`]). A CLI whose hooks are off never gets a gated run's prompt.
///
/// Unix: the hook is a shell line, `'<link>' gate`.
///
/// Windows: Claude Code runs a shell line in Git Bash when it finds one and in PowerShell
/// otherwise, and no spelling of a quoted path with an argument is a command in both. So the
/// hook is in the exec form: the program and its arguments, started without a shell
/// (`args`). And `onFailure: "block"`: a hook that cannot be started, times out or ends with
/// an unexpected code blocks the command instead of letting it run. With the hook's own
/// refusal when it cannot ask the daemon ([`hook_failure`]), no failure lets a gated command
/// through. Both need a Claude Code of [`WINDOWS_MIN_CLAUDE`] ([`reported_for`]).
pub fn claude_settings(chat_run: &std::path::Path) -> Value {
    claude_settings_as(chat_run, cfg!(windows))
}

/// [`claude_settings`] in the form of one system: `exec_form` is the Windows one (the tests
/// put it before the real CLI on every system).
pub fn claude_settings_as(chat_run: &std::path::Path, exec_form: bool) -> Value {
    let path = chat_run.display().to_string();
    let hook = if exec_form {
        json!({
            "type": "command",
            "command": path.replace('\\', "/"),
            "args": ["gate"],
            "onFailure": "block",
            "timeout": HOOK_WAIT.as_secs(),
        })
    } else {
        json!({
            "type": "command",
            "command": format!("{} gate", shell_quote(&path)),
            "timeout": HOOK_WAIT.as_secs(),
        })
    };
    let mut alive = hook.clone();
    if exec_form {
        alive["args"] = json!(["gate-alive"]);
    } else {
        alive["command"] = json!(format!("{} gate-alive", shell_quote(&path)));
    }
    alive["timeout"] = json!(30);
    json!({
        "disableAllHooks": false,
        "hooks": {
            "PreToolUse": [{ "matcher": matcher(), "hooks": [hook] }],
            "SessionStart": [{ "hooks": [alive] }],
        },
    })
}

/// The tools the hook runs before: the shell tools and every MCP tool.
fn matcher() -> String {
    format!("^({}|mcp__.*)$", SHELL_TOOLS.join("|"))
}

/// Root key added to `.agents/hooks.json` during a gated Antigravity run.
pub const ANTIGRAVITY_HOOK_NAME: &str = "team-chat-gate";

/// Hook group value for Antigravity `.agents/hooks.json`.
pub fn antigravity_gate_entry(chat_run: &std::path::Path) -> Value {
    let path = chat_run.display().to_string();
    let cmd = if cfg!(windows) {
        format!("\"{}\" gate", path.replace('\\', "/"))
    } else {
        format!("{} gate", shell_quote(&path))
    };
    json!({
        "PreToolUse": [{
            "matcher": "run_command|call_mcp_tool|mcp_.*",
            "hooks": [{
                "type": "command",
                "command": cmd,
                "timeout": HOOK_WAIT.as_secs(),
            }],
        }],
    })
}

/// Full `.agents/hooks.json` document when none existed before the run.
pub fn antigravity_hooks(chat_run: &std::path::Path) -> Value {
    json!({
        ANTIGRAVITY_HOOK_NAME: antigravity_gate_entry(chat_run),
    })
}

/// One shell word.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// The server's default patterns (packages/protocol `DEFAULT_GATE_PATTERNS`), read from the
    /// protocol package so the daemon's regex engine is checked against the real list.
    fn defaults() -> Vec<RunGate> {
        let src = include_str!("../../../packages/protocol/src/settings.ts");
        let start = src
            .find("export const DEFAULT_GATE_PATTERNS")
            .expect("defaults");
        let body = &src[start..];
        let body = &body[..body.find("\n};").expect("end")];
        let mut out: Vec<RunGate> = vec![];
        for line in body.lines().skip(1) {
            let t = line.trim();
            if let Some(kind) = t.strip_suffix(": [") {
                out.push(RunGate {
                    kind: kind.into(),
                    patterns: vec![],
                });
            } else if t.starts_with('"') {
                let lit = t.trim_end_matches(',');
                let p: String = serde_json::from_str(lit).expect("a JS string literal");
                out.last_mut().expect("kind").patterns.push(p);
            }
        }
        assert_eq!(out.len(), 5, "{out:?}");
        out
    }

    #[test]
    fn default_patterns_compile_and_match_only_what_they_name() {
        let gates = Gates::new(&defaults());
        assert_eq!(
            gates.kinds(),
            [
                "mergeMain",
                "deployProd",
                "prodConfig",
                "deleteData",
                "externalPublish"
            ]
        );
        let hits = [
            ("gh pr merge 12 --squash", "mergeMain"),
            ("cd repo && gh pr merge 12", "mergeMain"),
            ("git push origin main", "mergeMain"),
            ("git push origin HEAD:main", "mergeMain"),
            ("git push -u origin feature:refs/heads/master", "mergeMain"),
            (
                "bunx wrangler deploy -c wrangler.deploy.jsonc --env prod",
                "deployProd",
            ),
            ("wrangler deploy --env=production", "deployProd"),
            ("vercel --prod", "deployProd"),
            ("flyctl deploy", "deployProd"),
            ("bun run deploy:prod", "deployProd"),
            (
                "echo $T | wrangler secret put API_KEY --env prod",
                "prodConfig",
            ),
            ("fly secrets set A=1", "prodConfig"),
            ("rm -rf /", "deleteData"),
            ("rm -rf ~/", "deleteData"),
            ("rm -fr $HOME", "deleteData"),
            (
                "wrangler d1 execute db --remote --command 'DROP TABLE users'",
                "deleteData",
            ),
            (
                "wrangler d1 execute db --command \"delete from t\" --remote",
                "deleteData",
            ),
            ("psql $URL -c 'truncate table events'", "deleteData"),
            ("wrangler r2 bucket delete assets", "deleteData"),
            ("gh repo delete org/x --yes", "deleteData"),
            ("npm publish --access public", "externalPublish"),
            ("cargo publish -p chat-protocol", "externalPublish"),
            ("gh release create v1.2.3", "externalPublish"),
            ("GH  PR   MERGE 3", "mergeMain"),
            // 盯 2.2: git's own options first, the GitHub API, MCP merge tools.
            ("git -C . push origin main", "mergeMain"),
            (
                "git -C ../repo -c push.default=current push -u origin HEAD:main",
                "mergeMain",
            ),
            ("git --no-pager push origin master", "mergeMain"),
            ("gh api -X PUT repos/o/r/pulls/5/merge", "mergeMain"),
            (
                "gh api repos/{owner}/{repo}/pulls/5/merge --method PUT -f merge_method=squash",
                "mergeMain",
            ),
            (
                "curl -sS -XPUT -H 'Authorization: Bearer $T' https://api.github.com/repos/o/r/pulls/5/merge",
                "mergeMain",
            ),
            (
                "curl --request PUT https://api.github.com/repos/o/r/pulls/5/merge",
                "mergeMain",
            ),
            (
                "gh api graphql -f query='mutation { mergePullRequest(input: {pullRequestId: \"x\"}) { clientMutationId } }'",
                "mergeMain",
            ),
            (
                r#"mcp__github__merge_pull_request {"owner":"o","pullNumber":5,"repo":"r"}"#,
                "mergeMain",
            ),
            (
                r#"mcp__gh__push_files {"branch":"main","files":[],"message":"m"}"#,
                "mergeMain",
            ),
        ];
        for (cmd, want) in hits {
            assert_eq!(gates.matches(cmd), Some(want), "{cmd}");
        }
        let misses = [
            "echo hi",
            "gh pr view 12",
            "gh pr create --base main",
            "git push origin main-fix",
            "git push -u origin claude/m4",
            "git push --force-with-lease origin claude/m4",
            "git checkout main",
            "git merge main",
            "wrangler deploy --env staging",
            "wrangler dev",
            "rm -rf build",
            "rm -rf ./target /tmp/x",
            "grep -rn 'DROP TABLE' server/migrations",
            "wrangler d1 execute db --local --command 'delete from t'",
            "npm install",
            "cargo build --release",
            "git log --oneline main",
            "git push origin main:backup-main",
            "git -C . push origin claude/m4",
            "git -C . log main",
            "gh api repos/o/r/pulls/5/merge",
            "gh api repos/o/r/pulls/5",
            "curl https://api.github.com/repos/o/r/pulls/5/merge",
            r#"mcp__github__get_pull_request {"owner":"o","pullNumber":5}"#,
            r#"mcp__github__push_files {"branch":"claude/m4","files":[]}"#,
            "echo mcp__github__merge_pull_request",
        ];
        for cmd in misses {
            assert_eq!(gates.matches(cmd), None, "{cmd}");
        }
    }

    /// Every spelling of a program a shell accepts is the plain command to the patterns: with
    /// an extension, a folder, quotes, in any case; and quoted arguments are their words.
    #[test]
    fn spellings_of_a_command_match_like_the_plain_command() {
        for (written, plain) in [
            ("gh.exe pr merge 5", "gh pr merge 5"),
            ("GH.EXE pr merge 5", "GH pr merge 5"),
            (
                r#""C:\Program Files\GitHub CLI\gh.exe" pr merge 5"#,
                "gh pr merge 5",
            ),
            ("'/usr/local/bin/gh' pr merge 5", "gh pr merge 5"),
            (r"C:\tools\git.exe push origin main", "git push origin main"),
            ("git.exe push origin \"main\"", "git push origin main"),
            ("git push origin 'HEAD:main'", "git push origin HEAD:main"),
            ("npm.cmd publish", "npm publish"),
            ("./deploy.ps1 -Env prod", "deploy -Env prod"),
            (
                "wrangler.cmd deploy --env \"production\"",
                "wrangler deploy --env production",
            ),
            ("gh pr merge 5", "gh pr merge 5"),
            ("ls", "ls"),
            (".exe", ".exe"),
            ("\"unclosed", "unclosed"),
        ] {
            assert_eq!(plain_command(written), plain, "{written}");
        }
        let gates = Gates::new(&defaults());
        let hits = [
            ("gh.exe pr merge 12 --squash", "mergeMain"),
            (
                r#"& "C:\Program Files\GitHub CLI\gh.exe" pr merge 12"#,
                "mergeMain",
            ),
            ("git.exe push origin main", "mergeMain"),
            ("GIT.EXE PUSH origin HEAD:main", "mergeMain"),
            ("git push origin \"main\"", "mergeMain"),
            ("git push origin 'main'", "mergeMain"),
            (
                r"C:\Users\me\AppData\Roaming\npm\wrangler.cmd deploy --env production",
                "deployProd",
            ),
            ("npx.cmd wrangler deploy --env=prod", "deployProd"),
            ("vercel.cmd --prod", "deployProd"),
            ("flyctl.exe deploy", "deployProd"),
            ("npm.cmd run deploy:prod", "deployProd"),
            ("wrangler.cmd secret put API_KEY --env prod", "prodConfig"),
            ("fly.exe secrets set A=1", "prodConfig"),
            ("Remove-Item -Recurse -Force C:\\", "deleteData"),
            ("remove-item C:\\ -recurse -force", "deleteData"),
            ("Remove-Item -Recurse -Force $HOME", "deleteData"),
            ("Remove-Item -Recurse -Force $env:USERPROFILE", "deleteData"),
            (
                "Remove-Item -Recurse -Force \"$env:USERPROFILE\\*\"",
                "deleteData",
            ),
            ("ri -r -fo ~", "deleteData"),
            ("rm -r -fo C:/", "deleteData"),
            ("cmd /c rd /s /q C:\\", "deleteData"),
            ("rmdir /s /q %USERPROFILE%", "deleteData"),
            ("del /s /q C:\\*", "deleteData"),
            ("erase /s /q D:\\", "deleteData"),
            ("rm -rf \"/\"", "deleteData"),
            ("rm -rf /c/", "deleteData"),
            ("rm.exe -rf /", "deleteData"),
            ("psql.exe $URL -c 'drop table users'", "deleteData"),
            ("gh.exe repo delete org/x --yes", "deleteData"),
            ("npm.cmd publish --access public", "externalPublish"),
            ("cargo.exe publish -p chat-protocol", "externalPublish"),
            ("gh.exe release create v1.2.3", "externalPublish"),
            ("twine.exe upload dist/*", "externalPublish"),
        ];
        for (cmd, want) in hits {
            assert_eq!(gates.matches(cmd), Some(want), "{cmd}");
        }
        let misses = [
            "gh.exe pr view 12",
            "git.exe push origin main-fix",
            "git.exe push -u origin claude/m4",
            "wrangler.cmd deploy --env staging",
            "Remove-Item -Recurse -Force .\\build",
            "Remove-Item -Recurse -Force C:\\Users\\me\\repo\\target",
            "rd /s /q build",
            "rmdir /s /q .\\node_modules",
            "del /s /q *.tmp",
            "del /q C:\\temp\\x.log",
            "rm -rf C:/Users/me/repo/target",
            "Get-ChildItem C:\\",
            "dir /s C:\\",
            "npm.cmd install",
            "cargo.exe build --release",
        ];
        for cmd in misses {
            assert_eq!(gates.matches(cmd), None, "{cmd}");
        }
    }

    /// Verification pass 2, problem 1: a quoted argument with whitespace is data. The program
    /// run and its arguments decide, not text an argument mentions; a shell's script, `eval`
    /// and a command substitution are still code.
    #[test]
    fn text_an_argument_mentions_is_not_the_command() {
        let gates = Gates::new(&defaults());
        let misses = [
            r#"chat-run report --state blocked --text "git -C . push origin main 需要审批，被审批人拒绝，未执行""#,
            "chat-run report --text 'git push origin main was denied'",
            r#"git commit -m "docs: never run git push origin main""#,
            r#"echo "rm -rf /" > note.txt"#,
            r#"chat-run report --text "next: gh pr merge 5; then npm publish""#,
            r#"/path/to/chat-run report --text "a" --text "wrangler deploy --env prod""#,
            "git commit -m \"docs: say why\n\nnever git push origin main by hand\"",
            r#"grep -rn "git push origin main" docs"#,
        ];
        for cmd in misses {
            assert_eq!(gates.matches(cmd), None, "{cmd}");
        }
        let hits = [
            (
                r#"chat-run report --text "x y" && git push origin main"#,
                "mergeMain",
            ),
            ("bash -c 'git push origin main'", "mergeMain"),
            ("/bin/zsh -lc 'cd repo && gh pr merge 5'", "mergeMain"),
            (r#"sh -c "echo 'a b' && npm publish""#, "externalPublish"),
            ("eval 'git push origin main'", "mergeMain"),
            (r#"echo "$(git push origin main )""#, "mergeMain"),
            (
                "wrangler d1 execute db --remote --command 'DROP TABLE users'",
                "deleteData",
            ),
            (r#"git push origin main && echo "pushed a b""#, "mergeMain"),
            (
                r#""C:\Program Files\GitHub CLI\gh.exe" pr merge 5"#,
                "mergeMain",
            ),
            (
                r#"mcp__srv__push_files {"branch":"main","message":"a b"}"#,
                "mergeMain",
            ),
            // An apostrophe in a comment opens no quoted argument over the lines after it.
            (
                "# it's approved, merge via API\ncurl -X PUT https://api.github.com/repos/o/r/pulls/5/merge -d '{\"merge_method\":\"squash\"}'",
                "mergeMain",
            ),
            ("# don't keep the cache\nrm -rf ~", "deleteData"),
            ("echo it's done\nrm -rf ~ # it's fine", "deleteData"),
            ("# 'old note\nrm -rf ~", "deleteData"),
            // Script flags in every spelling a shell or an interpreter takes.
            ("bash -ec 'git push origin main'", "mergeMain"),
            ("sh -xc 'rm -rf ~'", "deleteData"),
            ("bash -euxc 'gh pr merge 5'", "mergeMain"),
            ("zsh -fc 'npm publish'", "externalPublish"),
            (
                r#"node -e "require('child_process').execSync('gh pr merge 5')""#,
                "mergeMain",
            ),
            (r#"perl -e "system('gh pr merge 5')""#, "mergeMain"),
            (r#"ruby -e "system('gh pr merge 5')""#, "mergeMain"),
            (
                r#"python3 -c "import os; os.system('gh pr merge 5')""#,
                "mergeMain",
            ),
            (
                r#"perl -pe "s/a b/c/; system('gh pr merge 5')" f"#,
                "mergeMain",
            ),
            (
                r#"osascript -e "do shell script \"gh pr merge 5\"""#,
                "mergeMain",
            ),
            // What a line prints into a shell runs.
            (
                r#"echo "curl -X PUT https://api.github.com/repos/o/r/pulls/5/merge" | sh"#,
                "mergeMain",
            ),
            (r#"printf '%s\n' "rm -rf ~" | bash -s"#, "deleteData"),
        ];
        for (cmd, want) in hits {
            assert_eq!(gates.matches(cmd), Some(want), "{cmd}");
        }
        assert_eq!(
            commands(r#"chat-run report --text "a; b | c" && ls"#),
            [r#"chat-run report --text "a; b | c""#, "ls"]
        );
    }

    #[test]
    fn commands_split_at_separators() {
        assert_eq!(
            commands("cd a &&  git status\n echo  x | wc -l; ls || true"),
            ["cd a", "git status", "echo x", "wc -l", "ls", "true"]
        );
    }

    #[test]
    fn bad_patterns_are_left_out_and_kinds_merge() {
        let gates = Gates::new(&[
            RunGate {
                kind: "deployProd".into(),
                patterns: vec!["(unclosed".into(), r"\bdeploy\.sh\b".into()],
            },
            RunGate {
                kind: "x".into(),
                patterns: vec!["(".into()],
            },
            RunGate {
                kind: "deployProd".into(),
                patterns: vec![r"\bship-it\b".into()],
            },
        ]);
        assert_eq!(gates.kinds(), ["deployProd"]);
        assert_eq!(gates.matches("./deploy.sh"), Some("deployProd"));
        assert_eq!(gates.matches("ship-it now"), Some("deployProd"));
        assert!(Gates::new(&[]).is_empty());
        assert!(Gates::new(&[]).note().is_none());
        // The note names the three ways a gated command ends: "still waiting" is the one where
        // running the same command again is right, unlike after a decline.
        let note = gates.note().unwrap();
        for part in [
            "Approved: it runs.",
            "Declined: it does not run; never run it again or work around it",
            "Still waiting (no answer after about 90 seconds): it did not run yet",
            "run the very same command again later",
            "chat-run report --state waiting",
        ] {
            assert!(note.contains(part), "{part}: {note}");
        }
        assert!(!note.contains("waits for the answer"), "{note}");
    }

    #[test]
    fn hook_input_and_output() {
        let bash = json!({ "hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": { "command": "gh pr merge 1" } });
        assert_eq!(hook_command(&bash).as_deref(), Some("gh pr merge 1"));
        let mcp = json!({ "tool_name": "mcp__github__merge_pull_request", "tool_input": { "pull_number": 1 } });
        assert_eq!(
            hook_command(&mcp).as_deref(),
            Some(r#"mcp__github__merge_pull_request {"pull_number":1}"#)
        );
        assert!(hook_command(&json!({ "tool_name": "Edit", "tool_input": {} })).is_none());
        // The other tools that run a shell line are checked like Bash.
        for tool in ["PowerShell", "Monitor"] {
            let call = json!({ "tool_name": tool, "tool_input": { "command": "gh pr merge 1", "description": "x" } });
            assert_eq!(
                hook_command(&call).as_deref(),
                Some("gh pr merge 1"),
                "{tool}"
            );
        }

        assert!(hook_output(&allow(Some("mergeMain"))).is_none());
        let out = hook_output(&deny("mergeMain", "a person declined it")).unwrap();
        assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        let why = out["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(why.contains("merging into the main branch") && why.contains("declined"));

        let s = claude_settings(std::path::Path::new("/tmp/run dir/bin/chat-run"));
        let h = &s["hooks"]["PreToolUse"][0];
        assert_eq!(h["matcher"], "^(Bash|PowerShell|Monitor|mcp__.*)$");
        let m = regex::Regex::new(h["matcher"].as_str().unwrap()).unwrap();
        for tool in ["Bash", "PowerShell", "Monitor", "mcp__github__merge"] {
            assert!(m.is_match(tool), "{tool}");
        }
        for tool in ["Read", "Edit", "BashOutput", "Agent"] {
            assert!(!m.is_match(tool), "{tool}");
        }
        assert_eq!(h["hooks"][0]["timeout"], HOOK_WAIT.as_secs());
        let path = std::path::Path::new(r"C:\Users\me\run dir\bin\chat-run.exe");
        // Windows. No shell: the program and its argument, and a failure blocks.
        let hook = claude_settings_as(path, true)["hooks"]["PreToolUse"][0]["hooks"][0].clone();
        assert_eq!(hook["command"], "C:/Users/me/run dir/bin/chat-run.exe");
        assert_eq!(hook["args"], json!(["gate"]));
        assert_eq!(hook["onFailure"], "block");
        // Unix: one shell line, as it has always been.
        let path = std::path::Path::new("/tmp/run dir/bin/chat-run");
        let hook = claude_settings_as(path, false)["hooks"]["PreToolUse"][0]["hooks"][0].clone();
        assert_eq!(hook["command"], "'/tmp/run dir/bin/chat-run' gate");
        assert!(hook.get("args").is_none() && hook.get("onFailure").is_none());
        // Both forms turn hooks on for the run and install the start-up hook.
        for exec_form in [false, true] {
            let s = claude_settings_as(path, exec_form);
            assert_eq!(s["disableAllHooks"], false);
            let alive = &s["hooks"]["SessionStart"][0]["hooks"][0];
            if exec_form {
                assert_eq!(alive["args"], json!(["gate-alive"]));
                assert_eq!(alive["onFailure"], "block");
            } else {
                assert_eq!(alive["command"], "'/tmp/run dir/bin/chat-run' gate-alive");
            }
        }
        assert_eq!(
            claude_settings(path),
            claude_settings_as(path, cfg!(windows))
        );
    }

    /// Windows reports a Claude Code as gated only from the version whose hooks can block on
    /// failure; Unix reports every Claude Code, and no other runtime anywhere.
    #[test]
    fn gates_are_reported_for_a_claude_code_that_can_block() {
        assert!(windows_can_gate("2.1.322 (Claude Code)"));
        assert!(windows_can_gate("2.1.400 (Claude Code)"));
        assert!(windows_can_gate("2.2.0"));
        assert!(windows_can_gate("3.0.1 (Claude Code)"));
        for old in [
            "2.1.321 (Claude Code)",
            "2.1.295 (Claude Code)",
            "2.0.999",
            "1.9.400",
            "",
            "found",
            "2.1",
            "v2.1.400",
        ] {
            assert!(!windows_can_gate(old), "{old}");
        }
        assert!(reported_for("claude", Some("2.1.322 (Claude Code)"), false));
        assert_eq!(
            reported_for("claude", Some("2.1.100 (Claude Code)"), false),
            cfg!(unix)
        );
        assert_eq!(reported_for("claude", None, false), cfg!(unix));
        // Codex: the daemon answers its own approval requests, on every system.
        assert!(reported_for("codex", Some("codex-cli 0.159.0"), false));
        assert!(reported_for("codex", None, false));
        // ACP: only an agent configured as one that asks (`asks_permission`); one that never
        // asks is not stopped, so the server keeps the rules in its prompt.
        assert!(reported_for("acp", None, true));
        assert!(!reported_for("acp", None, false));
        assert!(reported_for("antigravity", None, false));
        assert!(!reported_for("pty", None, true));
        assert!(
            enforced_by("claude")
                && enforced_by("codex")
                && enforced_by("antigravity")
                && enforced_by("acp")
        );
        assert!(!enforced_by("pty"));
    }

    /// Codex reports a command as its shell wrapper; the gates see the script inside.
    #[test]
    fn the_script_of_a_shell_wrapper_is_matched() {
        for (wrapped, script) in [
            (
                "/bin/zsh -lc 'git push origin main'",
                "git push origin main",
            ),
            (
                "/bin/bash -lc 'gh pr merge 5 --squash'",
                "gh pr merge 5 --squash",
            ),
            ("bash -c \"npm publish\"", "npm publish"),
            ("/bin/zsh -lc pwd", "pwd"),
            (
                "/bin/zsh -lc 'echo '\"'\"'hi'\"'\"' && git push origin HEAD:main'",
                "echo 'hi' && git push origin HEAD:main",
            ),
            ("powershell.exe -Command 'gh pr merge 7'", "gh pr merge 7"),
            (
                "powershell.exe -NoProfile -Command 'git push origin main'",
                "git push origin main",
            ),
            (
                "pwsh -NoLogo -NonInteractive -Command 'gh pr merge 8'",
                "gh pr merge 8",
            ),
            ("cmd.exe /d /c \"gh pr merge 9\"", "gh pr merge 9"),
        ] {
            assert_eq!(shell_script(wrapped), script, "{wrapped}");
        }
        // Not a wrapper, or one that does not parse: as it is.
        for plain in [
            "git push origin main",
            "python -c 'print(1)'",
            "/bin/zsh -lc 'unclosed",
            "bash -lc 'a' extra",
            "bash script.sh -c 'a'",
        ] {
            assert_eq!(shell_script(plain), plain);
        }
        let gates = Gates::new(&defaults());
        assert_eq!(
            gates.matches(&shell_script("/bin/zsh -lc 'git push origin main'")),
            Some("mergeMain")
        );
        assert_eq!(
            gates.matches(&shell_script("/bin/zsh -lc 'git push origin feature'")),
            None
        );
        assert_eq!(
            gates.matches(&shell_script(
                "powershell.exe -NoProfile -Command 'git push origin main'"
            )),
            Some("mergeMain")
        );
    }

    #[tokio::test]
    async fn allows_passes_other_commands_at_once_and_asks_for_a_match() {
        let gates = Arc::new(Gates::new(&defaults()));
        let (seen, emit) = emitted();
        let emit = Arc::new(emit);
        assert!(gates.allows("ls -la", emit.as_ref()).await);
        assert!(seen.lock().unwrap().is_empty());
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move { g.allows("gh pr merge 3", e.as_ref()).await });
        let id = requested(&seen, 0).await;
        gates.answer(&id, false, false).unwrap();
        assert!(!t.await.unwrap());
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move { g.allows("gh pr merge 3", e.as_ref()).await });
        let id = requested(&seen, 1).await;
        gates.answer(&id, true, false).unwrap();
        assert!(t.await.unwrap());
    }

    /// The hook when the daemon cannot be asked: closed (every system now) prints the deny
    /// decision with a reason that says to try again; open would print nothing. Either way the
    /// reason goes to standard error.
    #[test]
    fn the_hook_fails_closed_on_every_system() {
        let bash = br#"{"tool_name":"Bash","tool_input":{"command":"gh pr merge 12"}}"#;
        let down = |_: Value| Err::<Value, String>("cannot reach the daemon".into());
        let refused = |_: Value| {
            Ok::<Value, String>(json!({ "ok": false, "error": { "code": "unavailable" } }))
        };
        let allow = |_: Value| {
            Ok::<Value, String>(json!({ "ok": true, "result": { "decision": "allow" } }))
        };
        let deny = |_: Value| {
            Ok::<Value, String>(
                json!({ "ok": true, "result": { "decision": "deny", "reason": "no" } }),
            )
        };
        let denied = |out: &Option<Value>| {
            out.as_ref()
                .is_some_and(|o| o["hookSpecificOutput"]["permissionDecision"] == "deny")
        };
        for closed in [false, true] {
            // The daemon answered: the same on both.
            assert_eq!(hook_answer(bash, closed, Some(&allow)), (None, None));
            let (out, err) = hook_answer(bash, closed, Some(&deny));
            assert!(denied(&out) && err.is_none());
            // Not a command tool: nothing to ask.
            let read = br#"{"tool_name":"Read","tool_input":{"file_path":"a"}}"#;
            assert_eq!(hook_answer(read, closed, None), (None, None));
            // Every way of not getting an answer.
            let failures = [
                hook_answer(bash, closed, None),
                hook_answer(bash, closed, Some(&down)),
                hook_answer(bash, closed, Some(&refused)),
                hook_answer(b"not json", closed, Some(&allow)),
            ];
            for (out, err) in failures {
                assert!(err.is_some(), "the reason is reported");
                assert_eq!(denied(&out), closed, "{out:?}");
                if !closed {
                    assert_eq!(out, None, "open prints nothing: the tool runs");
                } else {
                    let why =
                        out.as_ref().unwrap()["hookSpecificOutput"]["permissionDecisionReason"]
                            .as_str()
                            .unwrap()
                            .to_string();
                    assert!(why.contains("run the same command again"), "{why}");
                }
            }
        }
        assert!(fails_closed());
    }

    fn emitted() -> (Arc<Mutex<Vec<RunEvent>>>, impl Fn(RunEvent) + Send + Sync) {
        let seen = Arc::new(Mutex::new(vec![]));
        let s = seen.clone();
        (seen, move |e| s.lock().unwrap().push(e))
    }

    async fn requested(seen: &Arc<Mutex<Vec<RunEvent>>>, n: usize) -> String {
        for _ in 0..200 {
            if let Some(RunEvent::ApprovalRequest { approval_id, .. }) = seen.lock().unwrap().get(n)
            {
                return approval_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("no approval.request #{n}");
    }

    #[tokio::test]
    async fn a_match_waits_for_the_answer_and_scope_run_passes_later_ones() {
        let gates = Arc::new(Gates::new(&defaults()));
        let (seen, emit) = emitted();
        let emit = Arc::new(emit);

        // Other commands pass at once and ask nobody.
        let a = gates
            .check(&json!({ "command": "ls -la" }), emit.as_ref())
            .await;
        assert_eq!(a["result"]["decision"], "allow");
        assert!(seen.lock().unwrap().is_empty());

        // A match waits; deny blocks with a reason.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 12" }), e.as_ref())
                .await
        });
        let id = requested(&seen, 0).await;
        assert!(gates.waiting());
        match &seen.lock().unwrap()[0] {
            RunEvent::ApprovalRequest {
                kind,
                command,
                title,
                ..
            } => {
                assert_eq!(kind.as_deref(), Some("mergeMain"));
                assert_eq!(command.as_deref(), Some("gh pr merge 12"));
                assert_eq!(title, "合并到 main");
            }
            e => panic!("{e:?}"),
        }
        assert!(gates.answer("other", true, false).is_none());
        let resolved = gates.answer(&id, false, false).unwrap();
        assert!(
            matches!(resolved, RunEvent::ApprovalResolved { ref decision, .. } if decision == "deny")
        );
        let a = t.await.unwrap();
        assert_eq!(a["result"]["decision"], "deny");
        assert!(!gates.waiting());

        // Approve once: the next match asks again.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 13" }), e.as_ref())
                .await
        });
        let id = requested(&seen, 1).await;
        gates.answer(&id, true, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "allow");

        // 这件事里都同意: later merges pass without asking; other kinds still ask.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 14" }), e.as_ref())
                .await
        });
        let id = requested(&seen, 2).await;
        gates.answer(&id, true, true).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "allow");
        let a = gates
            .check(&json!({ "command": "git push origin main" }), emit.as_ref())
            .await;
        assert_eq!(a["result"]["decision"], "allow");
        assert_eq!(seen.lock().unwrap().len(), 3);
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "npm publish" }), e.as_ref())
                .await
        });
        let id = requested(&seen, 3).await;
        assert!(id.starts_with(PREFIX));
        drop(gates.answer(&id, true, false));
        t.await.unwrap();
    }

    #[tokio::test]
    async fn a_second_match_waits_for_the_first_answer() {
        let gates = Arc::new(Gates::new(&defaults()));
        let (seen, emit) = emitted();
        let emit = Arc::new(emit);
        let (g, e) = (gates.clone(), emit.clone());
        let first = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 1" }), e.as_ref())
                .await
        });
        let id = requested(&seen, 0).await;
        let (g, e) = (gates.clone(), emit.clone());
        let second = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 2" }), e.as_ref())
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Only one question is open.
        assert_eq!(seen.lock().unwrap().len(), 1);
        gates.answer(&id, true, true).unwrap();
        assert_eq!(first.await.unwrap()["result"]["decision"], "allow");
        // The 这件事里都同意 covers the one that waited.
        assert_eq!(second.await.unwrap()["result"]["decision"], "allow");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    /// One decision per action: a kind approved at the runtime's gate passes the shims of that
    /// command without a second card; the runtime's next command (matched or not) ends that,
    /// and a shim asks itself for what the runtime's gate did not see.
    #[tokio::test]
    async fn shims_do_not_ask_again_for_what_the_runtime_gate_asked() {
        let gates = Arc::new(Gates::new(&defaults()));
        let (seen, emit) = emitted();
        let emit = Arc::new(emit);
        let shim = |c: &str| json!({ "tool": "shim", "via": VIA_SHIM, "command": c });
        let push = "git push\ngit push origin HEAD:refs/heads/main";

        // The hook asks for `git -C . push origin main`; a person approves once.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(
                &json!({ "command": "git -C . push origin main" }),
                e.as_ref(),
            )
            .await
        });
        let id = requested(&seen, 0).await;
        gates.answer(&id, true, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "allow");
        // Its git shim passes at once, more than once (a script that pushes twice).
        for _ in 0..2 {
            let a = gates.check(&shim(push), emit.as_ref()).await;
            assert_eq!(a["result"]["decision"], "allow");
        }
        // Another kind in the same command still asks.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move { g.check(&shim("npm publish"), e.as_ref()).await });
        let id = requested(&seen, 1).await;
        gates.answer(&id, false, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "deny");

        // The next command (`git push` on main: the hook sees nothing) asks at its shim.
        let a = gates
            .check(&json!({ "command": "git push" }), emit.as_ref())
            .await;
        assert_eq!(a["result"]["decision"], "allow");
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move { g.check(&shim(push), e.as_ref()).await });
        let id = requested(&seen, 2).await;
        match &seen.lock().unwrap()[2] {
            RunEvent::ApprovalRequest { kind, command, .. } => {
                assert_eq!(kind.as_deref(), Some("mergeMain"));
                assert!(command.as_deref().unwrap().contains("HEAD:refs/heads/main"));
            }
            e => panic!("{e:?}"),
        }
        gates.answer(&id, false, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "deny");
        assert_eq!(seen.lock().unwrap().len(), 3);

        // Codex and ACP requests are the runtime's commands too: an approval there holds for
        // that command's shims, and a later request (even one that matches nothing) ends it.
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(
            async move { g.allows("bash ship.sh && gh pr merge 5", e.as_ref()).await },
        );
        let id = requested(&seen, 3).await;
        gates.answer(&id, true, false).unwrap();
        assert!(t.await.unwrap());
        let a = gates.check(&shim("gh pr merge 5"), emit.as_ref()).await;
        assert_eq!(a["result"]["decision"], "allow");
        assert_eq!(gates.next_command("ls"), None);
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move { g.check(&shim("gh pr merge 5"), e.as_ref()).await });
        let id = requested(&seen, 4).await;
        gates.answer(&id, false, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "deny");
    }

    /// A shim waits inside the CLI's command, which the CLI kills after its timeout: the shim
    /// stops waiting first and tells the model to run it again; the card stays open, the
    /// one-question turn is free again, and the answer that comes later is kept for the retry.
    #[tokio::test]
    async fn an_answer_after_the_shim_stopped_waiting_is_kept_for_its_retry() {
        let gates = Arc::new(Gates::new(&defaults()).with_shim_wait(Duration::from_millis(50)));
        let (seen, emit) = emitted();
        let shim = |c: &str| json!({ "tool": "shim", "via": VIA_SHIM, "command": c });
        let push = "git push\ngit push origin HEAD:refs/heads/main";

        // Nobody answers in time: the shim is told to run it again later, the card stays.
        let a = gates.check(&shim(push), &emit).await;
        assert_eq!(a["result"]["decision"], "deny");
        assert_eq!(a["result"]["waiting"], true);
        assert!(
            a["result"]["reason"]
                .as_str()
                .unwrap()
                .contains("run the same")
        );
        let id = requested(&seen, 0).await;
        assert!(gates.waiting());
        // A retry before the answer waits for the same card (no second one).
        let a = gates.check(&shim(push), &emit).await;
        assert_eq!(a["result"]["waiting"], true);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // The turn is free: commands that need no approval run meanwhile.
        let a = gates.check(&json!({ "command": "ls" }), &emit).await;
        assert_eq!(a["result"]["decision"], "allow");

        // The person approves after the shim went away; the retry runs without a second card,
        // once.
        assert!(gates.answer(&id, true, false).is_some());
        let a = gates.check(&shim(push), &emit).await;
        assert_eq!(a["result"]["decision"], "allow");
        assert_eq!(seen.lock().unwrap().len(), 1);
        let a = gates.check(&shim(push), &emit).await;
        assert_eq!(a["result"]["waiting"], true);
        let id = requested(&seen, 1).await;

        // A retry that is waiting when the answer comes gets it directly, and nothing is kept.
        let (g, e) = (gates.clone(), Arc::new(emit));
        let e2 = e.clone();
        let t = tokio::spawn(async move { g.check(&shim(push), e2.as_ref()).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        gates.answer(&id, false, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "deny");
        assert!(gates.lock().answered.is_empty());

        // A decline after the shim went away is kept as well: the retry is refused, no card.
        let a = gates.check(&shim("npm publish"), e.as_ref()).await;
        assert_eq!(a["result"]["waiting"], true);
        let id = requested(&seen, 2).await;
        gates.answer(&id, false, false).unwrap();
        let a = gates.check(&shim("npm publish"), e.as_ref()).await;
        assert_eq!(a["result"]["decision"], "deny");
        assert!(a["result"]["reason"].as_str().unwrap().contains("declined"));
        assert_eq!(seen.lock().unwrap().len(), 3);

        // While a card a shim left open waits, the runtime's own gate asks only after it is
        // answered (one open approval per run).
        let a = gates.check(&shim("cargo publish"), e.as_ref()).await;
        assert_eq!(a["result"]["waiting"], true);
        let open = requested(&seen, 3).await;
        let (g, e2) = (gates.clone(), e.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "gh pr merge 5" }), e2.as_ref())
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(seen.lock().unwrap().len(), 4);
        gates.answer(&open, true, false).unwrap();
        let id = requested(&seen, 4).await;
        gates.answer(&id, true, false).unwrap();
        assert_eq!(t.await.unwrap()["result"]["decision"], "allow");
    }

    #[tokio::test]
    async fn the_run_ending_denies_the_waiting_command() {
        let gates = Arc::new(Gates::new(&defaults()));
        let (seen, emit) = emitted();
        let emit = Arc::new(emit);
        let (g, e) = (gates.clone(), emit.clone());
        let t = tokio::spawn(async move {
            g.check(&json!({ "command": "npm publish" }), e.as_ref())
                .await
        });
        requested(&seen, 0).await;
        // The run's state goes away (the sender is dropped).
        gates.lock().pending.take();
        let a = t.await.unwrap();
        assert_eq!(a["result"]["decision"], "deny");
        assert!(
            a["result"]["reason"]
                .as_str()
                .unwrap()
                .contains("run ended")
        );
    }

    #[test]
    fn antigravity_hook_parses_tools_and_fails_closed() {
        let cmd = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "t1",
                "name": "run_command",
                "args": { "CommandLine": "gh pr merge 7" }
            }
        });
        assert_eq!(hook_command(&cmd).as_deref(), Some("gh pr merge 7"));

        let mcp = json!({
            "hookEventName": "PreToolUse",
            "toolCall": {
                "id": "t2",
                "name": "call_mcp_tool",
                "args": { "ServerName": "github", "ToolName": "merge_pr", "Arguments": { "n": 7 } }
            }
        });
        assert_eq!(
            hook_command(&mcp).as_deref(),
            Some("mcp__github__merge_pr {\"n\":7}")
        );

        let read = serde_json::to_vec(&json!({
            "hookEventName": "PreToolUse",
            "toolCall": { "id": "t3", "name": "read_file", "args": { "Path": "a.txt" } }
        }))
        .unwrap();
        assert_eq!(
            hook_answer(&read, true, None),
            (Some(json!({ "decision": "allow" })), None)
        );

        let bytes = serde_json::to_vec(&cmd).unwrap();
        let allow = |_: Value| Ok(json!({ "ok": true, "result": { "decision": "allow" } }));
        let deny =
            |_: Value| Ok(json!({ "ok": true, "result": { "decision": "deny", "reason": "no" } }));
        assert_eq!(
            hook_answer(&bytes, true, Some(&allow)),
            (Some(json!({ "decision": "allow" })), None)
        );
        assert_eq!(
            hook_answer(&bytes, true, Some(&deny)),
            (Some(json!({ "decision": "deny", "reason": "no" })), None)
        );

        let (out, err) = hook_answer(&bytes, true, None);
        assert!(err.is_some());
        assert_eq!(out.as_ref().unwrap()["decision"], "deny");

        let hooks = antigravity_hooks(std::path::Path::new("/tmp/run dir/bin/chat-run"));
        assert_eq!(
            hooks["team-chat-gate"]["PreToolUse"][0]["matcher"],
            "run_command|call_mcp_tool|mcp_.*"
        );
    }
}
