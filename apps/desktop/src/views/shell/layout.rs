//! The window layout kept on this Mac (`layout.json` under the data root):
//! the v1 column widths (`views/columns.rs`) and, from 1.1.0, the rail mode
//! and the theme choice of 设置 → 外观. Every writer merges its own keys, so
//! an older build keeps reading the keys it knows. Only the app reads and
//! writes it; self-tests never do.

use std::sync::{
    Mutex, OnceLock,
    mpsc::{Sender, SyncSender, channel, sync_channel},
};

use crate::{app::RailMode, theme::ThemeChoice};

/// The v2 settings in `layout.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutPrefs {
    pub rail_mode: RailMode,
    pub theme: ThemeChoice,
}

enum WriteMsg {
    Save(serde_json::Map<String, serde_json::Value>),
    Flush(SyncSender<()>),
}

static CACHE: Mutex<Option<serde_json::Map<String, serde_json::Value>>> = Mutex::new(None);
static WRITER: OnceLock<Option<Sender<WriteMsg>>> = OnceLock::new();

fn read_disk() -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(crate::views::columns::layout_file())
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Snapshot of the cached `layout.json` object (reads disk at most once).
pub fn map() -> serde_json::Map<String, serde_json::Value> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(read_disk).clone()
}

/// One top-level key from the cached `layout.json` object.
pub fn get(key: &str) -> Option<serde_json::Value> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.get_or_insert_with(read_disk).get(key).cloned()
}

fn write_to_disk(newest: &serde_json::Map<String, serde_json::Value>) -> std::io::Result<()> {
    let path = crate::views::columns::layout_file();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = serde_json::to_vec(&serde_json::Value::Object(newest.clone())).unwrap_or_default();
    let tmp = path.with_extension("json.tmp");
    match std::fs::write(&tmp, &json).and_then(|()| std::fs::rename(&tmp, &path)) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(&path, &json)
        }
    }
}

fn writer() -> Option<&'static Sender<WriteMsg>> {
    WRITER
        .get_or_init(|| {
            let (tx, rx) = channel::<WriteMsg>();
            let spawned = std::thread::Builder::new()
                .name("layout-writer".into())
                .spawn(move || {
                    let mut last: Option<serde_json::Map<String, serde_json::Value>> = None;
                    let mut pending: Option<serde_json::Map<String, serde_json::Value>> = None;
                    let mut acks: Vec<SyncSender<()>> = Vec::new();
                    while let Ok(msg) = rx.recv() {
                        match msg {
                            WriteMsg::Save(map) => pending = Some(map),
                            WriteMsg::Flush(ack) => acks.push(ack),
                        }
                        while let Ok(next) = rx.try_recv() {
                            match next {
                                WriteMsg::Save(map) => pending = Some(map),
                                WriteMsg::Flush(ack) => acks.push(ack),
                            }
                        }
                        if let Some(newest) = pending.take()
                            && last.as_ref() != Some(&newest)
                        {
                            match write_to_disk(&newest) {
                                Ok(()) => last = Some(newest),
                                Err(error) => {
                                    tracing::warn!("layout: could not save the layout: {error}");
                                }
                            }
                        }
                        for ack in acks.drain(..) {
                            let _ = ack.send(());
                        }
                    }
                });
            match spawned {
                Ok(_) => Some(tx),
                Err(error) => {
                    tracing::warn!("layout: could not start writer thread: {error}");
                    None
                }
            }
        })
        .as_ref()
}

/// Waits for any queued `layout.json` write to finish on disk (called before exit).
pub fn flush() {
    let Some(Some(tx)) = WRITER.get() else {
        return;
    };
    let (ack_tx, ack_rx) = sync_channel(1);
    if tx.send(WriteMsg::Flush(ack_tx)).is_ok() {
        let _ = ack_rx.recv();
    }
}

/// Reads the v2 settings; anything missing or unknown is the default.
pub fn load() -> LayoutPrefs {
    parse(&map())
}

fn parse(map: &serde_json::Map<String, serde_json::Value>) -> LayoutPrefs {
    let text = |k: &str| map.get(k).and_then(|v| v.as_str()).unwrap_or_default();
    LayoutPrefs {
        rail_mode: RailMode::from_slug(text("rail_mode")).unwrap_or_default(),
        theme: ThemeChoice::from_slug(text("theme")).unwrap_or_default(),
    }
}

/// Sets `keys` in `layout.json` and keeps every other key. Updates the
/// in-memory map immediately and coalesces disk writes on a background thread.
pub fn merge(keys: &[(&str, serde_json::Value)]) {
    let snapshot = {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let obj = cache.get_or_insert_with(read_disk);
        let mut changed = false;
        for (k, v) in keys {
            if obj.get(*k) != Some(v) {
                obj.insert((*k).to_string(), v.clone());
                changed = true;
            }
        }
        if !changed {
            return;
        }
        obj.clone()
    };
    if !crate::views::settings::prefs::saving() {
        return;
    }
    if let Some(tx) = writer()
        && tx.send(WriteMsg::Save(snapshot.clone())).is_ok()
    {
        return;
    }
    if let Err(error) = write_to_disk(&snapshot) {
        tracing::warn!("layout: could not save the layout: {error}");
    }
}

/// Saves the rail mode.
pub fn save_rail_mode(mode: RailMode) {
    merge(&[("rail_mode", serde_json::json!(mode.slug()))]);
}

/// Saves the theme choice.
pub fn save_theme(choice: ThemeChoice) {
    merge(&[("theme", serde_json::json!(choice.slug()))]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_keys_sit_beside_the_column_widths() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"sidebar":250.0,"topic_list":300.0,"rail_mode":"member","theme":"dark"}"#,
        )
        .unwrap();
        let prefs = parse(v.as_object().unwrap());
        assert_eq!(prefs.rail_mode, RailMode::Member);
        assert_eq!(prefs.theme, ThemeChoice::Dark);
        // A 1.0.x file has only the widths: the defaults.
        let old: serde_json::Value = serde_json::from_str(r#"{"sidebar":250.0}"#).unwrap();
        assert_eq!(parse(old.as_object().unwrap()), LayoutPrefs::default());
    }

    #[test]
    fn flush_is_safe_before_any_write() {
        flush();
    }
}
