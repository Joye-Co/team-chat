//! The settings that stay on this Mac (NATIVE.md §8): the 通用 choices, the
//! 消息文字大小 of 外观 and the pane the window opened last. They are kept
//! under one `settings` key in `layout.json`, beside the column widths; a
//! self-test reads the defaults and never writes.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};

/// The smallest and largest 消息文字大小, in points; 14 is the default (§3).
pub const MESSAGE_SIZE_MIN: u8 = 12;
pub const MESSAGE_SIZE_MAX: u8 = 18;
pub const MESSAGE_SIZE_DEFAULT: u8 = 14;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalPrefs {
    /// 启动时: open the last 话题 (else 首页).
    pub launch_last_topic: bool,
    /// 登录时启动.
    pub launch_at_login: bool,
    /// 菜单栏里显示.
    pub menu_bar: bool,
    /// 声音.
    pub sound: bool,
    /// 消息文字大小 in points.
    pub message_size: u8,
    /// The slug of the pane shown last.
    pub last_pane: Option<String>,
    /// Shortcuts changed in 快捷键: a menu action's name → its keystroke
    /// ("cmd-shift-k"), or "" when the shortcut was removed.
    pub shortcuts: std::collections::BTreeMap<String, String>,
    /// 有新版本时自动下载.
    pub auto_download: bool,
    /// 更新后告诉我改了什么: the 已更新到 sheet after an update.
    pub show_whats_new: bool,
    /// The version this Mac last opened, so the 已更新到 sheet shows once.
    pub last_seen_version: Option<String>,
    // Usable: `github_prompted` (the one-time 连接 GitHub prompt) is gone; an older file's
    // key is ignored on read and dropped on the next write.
}

impl Default for LocalPrefs {
    fn default() -> Self {
        Self {
            launch_last_topic: false,
            launch_at_login: false,
            menu_bar: true,
            sound: true,
            message_size: MESSAGE_SIZE_DEFAULT,
            last_pane: None,
            shortcuts: Default::default(),
            auto_download: true,
            show_whats_new: true,
            last_seen_version: None,
        }
    }
}

static CACHE: Mutex<Option<LocalPrefs>> = Mutex::new(None);
static SAVING: AtomicBool = AtomicBool::new(true);

/// Self-tests and screenshot scenes: use the defaults and never write. Only the first call
/// resets to the defaults: tests run in parallel, and a later call must not wipe what another
/// test just changed.
pub fn stop_saving() {
    if SAVING.swap(false, Ordering::SeqCst) {
        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(LocalPrefs::default());
    }
}

/// False in self-tests and screenshot scenes.
pub fn saving() -> bool {
    SAVING.load(Ordering::SeqCst)
}

fn read_file() -> LocalPrefs {
    crate::views::shell::layout::get("settings")
        .and_then(|v| serde_json::from_value::<LocalPrefs>(v).ok())
        .map(|mut p| {
            p.message_size = p.message_size.clamp(MESSAGE_SIZE_MIN, MESSAGE_SIZE_MAX);
            p
        })
        .unwrap_or_default()
}

/// The current settings.
pub fn get() -> LocalPrefs {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(read_file).clone()
}

/// Snapshot of action names that have custom shortcuts (one lock per render frame).
pub fn custom_shortcut_actions() -> std::collections::BTreeSet<String> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .get_or_insert_with(read_file)
        .shortcuts
        .keys()
        .cloned()
        .collect()
}

/// Fast read of `message_size` without cloning `shortcuts` or `last_pane`.
pub fn message_size() -> u8 {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(read_file).message_size
}

/// Updates the in-memory settings cache without serializing to `layout.json` yet
/// (for high-frequency slider drags; pair with [`flush`]).
pub fn set_in_memory(f: impl FnOnce(&mut LocalPrefs)) {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let prefs = cache.get_or_insert_with(read_file);
    f(prefs);
}

/// Persists the current in-memory settings cache to `layout.json` (unless a self-test runs).
pub fn flush() {
    if !SAVING.load(Ordering::SeqCst) {
        return;
    }
    let next = get();
    if let Ok(value) = serde_json::to_value(&next) {
        crate::views::shell::layout::merge(&[("settings", value)]);
    }
}

/// Changes the settings and saves them (unless a self-test runs or nothing changed).
pub fn update(f: impl FnOnce(&mut LocalPrefs)) {
    let next = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let prefs = cache.get_or_insert_with(read_file);
        let before = prefs.clone();
        f(prefs);
        if *prefs == before {
            return;
        }
        prefs.clone()
    };
    if SAVING.load(Ordering::SeqCst)
        && let Ok(value) = serde_json::to_value(&next)
    {
        crate::views::shell::layout::merge(&[("settings", value)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_keys_read_as_defaults() {
        let p: LocalPrefs = serde_json::from_str(r#"{"sound":false}"#).unwrap();
        assert!(!p.sound);
        assert!(p.menu_bar);
        assert_eq!(p.message_size, MESSAGE_SIZE_DEFAULT);
        assert_eq!(p.last_pane, None);
        assert!(p.auto_download && p.show_whats_new);
        assert_eq!(p.last_seen_version, None);
    }

    /// An older file's `github_prompted` reads fine and is never written back.
    #[test]
    fn the_old_github_prompt_key_is_ignored() {
        let p: LocalPrefs =
            serde_json::from_str(r#"{"sound":false,"github_prompted":["s#m"]}"#).unwrap();
        assert!(!p.sound);
        let out = serde_json::to_string(&p).unwrap();
        assert!(!out.contains("github"), "{out}");
    }
}
