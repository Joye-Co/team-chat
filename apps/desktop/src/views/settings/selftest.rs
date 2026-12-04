//! `desktop --selftest-settings --report <path> [--live <url> --token-file <path>]`
//!
//! Opens the settings window without a Dock icon and without focus, walks
//! every page and drives the forms through the views: save the profile,
//! invite a person, add an outside bot member and a runner-backed one, add a
//! machine, change a level, deactivate and reactivate, the last-owner rule,
//! group prefs, unfollow, and diagnostics. Writes a JSON report (never a
//! secret: only whether each one has the right shape) and exits.
//!
//! Without `--live` it uses the fake provider. With `--live` it signs in to
//! that server with the chat-core provider (owner token from the file, kept in
//! memory, cache in a temporary folder that is removed at the end). Use a
//! local `wrangler dev`: the test writes members, invites and machines.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{ActivationPolicy, AnyWindowHandle, App, AsyncApp, Entity};
use gpui_component::WindowExt as _;
use serde_json::{Value, json};

use super::{
    Page, SettingsView,
    account::AccountPage,
    machines::{MachineForm, open_add_machine},
    members::{BotForm, InviteForm, open_add_bot, open_invite},
    widgets::Status,
};
use crate::{
    app::Services,
    data::{
        AdminError, ChatProvider, ConnectionState, Credential, LoginRequest, MemberLevel,
        NotifyLevel, SessionState, TeamRole,
    },
    fake,
    provider::{CoreProvider, ProviderConfig, session::TokenStorage},
};

pub type Finish = fn(&PathBuf, Value, bool, &mut App);

const STEP_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(25);

pub struct Args {
    pub report: PathBuf,
    pub live: Option<(String, PathBuf)>,
}

/// Parses `--selftest-settings` arguments. `None` when not asked for.
pub fn args() -> Option<Result<Args, String>> {
    let all: Vec<String> = std::env::args().skip(1).collect();
    if !all.iter().any(|a| a == "--selftest-settings") {
        return None;
    }
    let value = |flag: &str| {
        all.iter()
            .position(|a| a == flag)
            .and_then(|i| all.get(i + 1).cloned())
    };
    let Some(report) = value("--report") else {
        return Some(Err("--selftest-settings needs --report <path>".into()));
    };
    let live = match (value("--live"), value("--token-file")) {
        (Some(url), Some(file)) => Some((url, PathBuf::from(file))),
        (None, None) => None,
        _ => return Some(Err("--live needs --token-file <path>".into())),
    };
    Some(Ok(Args {
        report: report.into(),
        live,
    }))
}

async fn wait_for<T>(
    cx: &mut AsyncApp,
    mut check: impl FnMut(&mut AsyncApp) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(v) = check(cx) {
            return Some(v);
        }
        if Instant::now() > deadline {
            return None;
        }
        cx.background_executor().timer(POLL).await;
    }
}

/// Waits until a form left the busy state: `Ok(())` when `done`, else the
/// failure text.
async fn settled<V: 'static>(
    form: &Entity<V>,
    cx: &mut AsyncApp,
    done: impl Fn(&V) -> bool,
    status: impl Fn(&V) -> Status,
) -> Result<(), String> {
    let r = wait_for(cx, |cx| {
        cx.update(|cx| {
            let f = form.read(cx);
            if done(f) {
                Some(Ok(()))
            } else if let Status::Failed(t) = status(f) {
                Some(Err(t.to_string()))
            } else {
                None
            }
        })
    })
    .await;
    r.unwrap_or_else(|| Err("timed out".into()))
}

/// `XXXX-XXXX` (or the earlier `XXXX-XXXX-XXXX`).
fn invite_code_shape(code: &str) -> bool {
    let parts: Vec<&str> = code.split('-').collect();
    matches!(parts.len(), 2 | 3)
        && parts
            .iter()
            .all(|p| p.len() == 4 && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

pub fn run(args: Args, finish: Finish, cx: &mut App) {
    cx.set_activation_policy(ActivationPolicy::Accessory);
    super::prefs::stop_saving();
    let report = args.report.clone();
    let mut live_provider: Option<Arc<CoreProvider>> = None;
    let mut data_root = None;
    let provider: Arc<dyn ChatProvider> = match &args.live {
        None => fake::FakeProvider::new(),
        Some((url, file)) => {
            let credential = std::fs::read_to_string(file)
                .ok()
                .and_then(|t| Credential::from_input(&t));
            let Some(credential @ Credential::Token(_)) = credential else {
                finish(
                    &report,
                    json!({ "ok": false, "error": "the token file must hold an owner token" }),
                    false,
                    cx,
                );
                return;
            };
            let root = std::env::temp_dir().join(format!(
                "{}-selftest-settings-{}",
                env!("PRODUCT_SLUG"),
                std::process::id()
            ));
            let core = CoreProvider::new(ProviderConfig {
                data_root: root.clone(),
                tokens: TokenStorage::memory(),
                restore: false,
            });
            core.login(LoginRequest {
                server_url: url.clone(),
                credential,
                device_name: "selftest-settings".into(),
            });
            data_root = Some(root);
            live_provider = Some(core.clone());
            core
        }
    };
    let live = args.live.is_some();
    let services = Services::new(provider, cx);

    let timeout_report = report.clone();
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_secs(180))
            .await;
        cx.update(|cx| {
            finish(
                &timeout_report,
                json!({ "ok": false, "error": "timed out" }),
                false,
                cx,
            )
        });
    })
    .detach();

    cx.spawn(async move |cx| {
        let (ok, json) = drive(services, live, cx).await;
        if let Some(core) = &live_provider {
            core.sign_out_local_for_selftest();
        }
        if let Some(root) = &data_root {
            let _ = std::fs::remove_dir_all(root);
        }
        cx.update(|cx| finish(&report, json, ok, cx));
    })
    .detach();
}

async fn drive(services: Services, live: bool, cx: &mut AsyncApp) -> (bool, Value) {
    let provider = services.provider.clone();
    let mut checks = serde_json::Map::new();
    let mut errors = serde_json::Map::new();
    let mut check = |name: &str, result: Result<(), String>| {
        checks.insert(name.into(), Value::Bool(result.is_ok()));
        if let Err(e) = result {
            errors.insert(name.into(), Value::String(e));
        }
    };

    // Signed in as an owner (and online, for a live server).
    let me = wait_for(cx, |_| match provider.session() {
        SessionState::SignedIn { me, .. }
            if !live || provider.connection() == ConnectionState::Online =>
        {
            Some(me)
        }
        _ => None,
    })
    .await;
    let Some(me) = me else {
        return (false, json!({ "ok": false, "error": "not signed in" }));
    };
    check(
        "signed_in_as_owner",
        (me.level == MemberLevel::Owner)
            .then_some(())
            .ok_or("not an owner".into()),
    );
    if live {
        // The directory and groups arrive with the welcome.
        wait_for(cx, |_| (!provider.groups().is_empty()).then_some(())).await;
    }

    let opened = cx.update(|cx| super::open_window(services.clone(), Page::Account, false, cx));
    let (handle, view): (AnyWindowHandle, Entity<SettingsView>) = match opened {
        Ok(v) => v,
        Err(e) => return (false, json!({ "ok": false, "error": e })),
    };

    // Every page can be shown. Use `show()` inside `handle.update` so every lazy
    // pane is constructed synchronously without racing an unfocused paint timer.
    let mut pages_ok = true;
    for page in Page::ALL {
        let shown = handle
            .update(cx, |_, window, cx| {
                view.update(cx, |v, cx| v.show(page, window, cx));
                view.read(cx).page() == page
            })
            .unwrap_or(false);
        pages_ok &= shown;
    }
    check(
        "every_page_shows",
        pages_ok.then_some(()).ok_or("page switch".into()),
    );

    // 账号: save the profile through the pane.
    let Some(profile) = cx.update(|cx| view.read(cx).account().cloned()) else {
        return (false, json!({ "ok": false, "error": "account pane" }));
    };
    let new_role = format!("自测 {}", chrono::Local::now().format("%H%M%S"));
    let old_role = me.role.clone().unwrap_or_default();
    let _ = handle.update(cx, |_, window, cx| {
        profile.update(cx, |p, cx| {
            p.set_values(&me.name, &new_role, window, cx);
            p.save(window, cx);
        })
    });
    let saved = settled(
        &profile,
        cx,
        |p| matches!(p.status(), Status::Done(_)),
        |p| p.status().clone(),
    )
    .await;
    let role_seen = wait_for(cx, |_| match provider.session() {
        SessionState::SignedIn { me, .. } if me.role.as_deref() == Some(new_role.as_str()) => {
            Some(())
        }
        _ => None,
    })
    .await;
    check(
        "profile_saves_role",
        saved.and(role_seen.ok_or("session not updated".into())),
    );
    let _ = handle.update(cx, |_, window, cx| {
        profile.update(cx, |p, cx| {
            p.set_values(&me.name, &old_role, window, cx);
            p.save(window, cx);
        })
    });
    let _ = settled(
        &profile,
        cx,
        |p| matches!(p.status(), Status::Done(_)),
        |p| p.status().clone(),
    )
    .await;

    // 成员: invite a person.
    let stamp = chrono::Local::now().format("%H%M%S").to_string();
    let invite: Option<Entity<InviteForm>> = handle
        .update(cx, |_, window, cx| {
            let form = open_invite(services.clone(), window, cx);
            form.update(cx, |f, cx| {
                f.fill(&format!("自测邀请 {stamp}"), window, cx);
                f.submit(cx);
            });
            form
        })
        .ok();
    let invite_result = match &invite {
        Some(form) => settled(form, cx, |f| f.created().is_some(), |f| f.status().clone()).await,
        None => Err("no window".into()),
    };
    let invite_shape = invite_result.and_then(|_| {
        let form = invite.as_ref().unwrap();
        cx.update(|cx| {
            let c = form.read(cx).created().cloned().unwrap();
            let link = c.download_url.expose();
            if !invite_code_shape(c.code.expose()) {
                Err("code shape".to_string())
            } else if !link.contains("/download#code=") || !link.ends_with(c.code.expose()) {
                Err("download link".to_string())
            } else {
                Ok(())
            }
        })
    });
    check("invite_shows_code_and_link", invite_shape);
    let _ = handle.update(cx, |_, window, cx| window.close_all_dialogs(cx));

    // 成员: an outside bot member gets a credential shown once.
    let bot_name = format!("自测助手 {stamp}");
    let bot = open_bot(&handle, &services, &bot_name, None, cx);
    let bot_result = match &bot {
        Some(form) => settled(form, cx, |f| f.created().is_some(), |f| f.status().clone()).await,
        None => Err("no window".into()),
    };
    let bot_member = bot
        .as_ref()
        .and_then(|f| cx.update(|cx| f.read(cx).created().cloned()));
    check(
        "bot_member_credential_shown",
        bot_result.and_then(|_| match &bot_member {
            Some(b)
                if b.credential
                    .as_ref()
                    .is_some_and(|c| c.expose().starts_with("tc_")) =>
            {
                Ok(())
            }
            _ => Err("no credential".into()),
        }),
    );
    let _ = handle.update(cx, |_, window, cx| window.close_all_dialogs(cx));

    // 成员: a runner-backed bot member needs no credential.
    let runner = open_bot(
        &handle,
        &services,
        &format!("自测跑腿 {stamp}"),
        Some("main"),
        cx,
    );
    let runner_result = match &runner {
        Some(form) => settled(form, cx, |f| f.created().is_some(), |f| f.status().clone()).await,
        None => Err("no window".into()),
    };
    check(
        "runner_member_without_credential",
        runner_result.and_then(|_| {
            let created = cx.update(|cx| runner.as_ref().unwrap().read(cx).created().cloned());
            match created {
                Some(c) if c.credential.is_none() => Ok(()),
                _ => Err("credential shown".into()),
            }
        }),
    );
    let _ = handle.update(cx, |_, window, cx| window.close_all_dialogs(cx));

    // 成员: change the 身份 (所有者 only), deactivate and reactivate the outside bot member.
    let Some(members) = cx.update(|cx| view.read(cx).members().cloned()) else {
        return (false, json!({ "ok": false, "error": "members pane" }));
    };
    if let Some(b) = &bot_member {
        let id = b.member.id.clone();
        let level_of = |provider: &Arc<dyn ChatProvider>, id: &str| {
            provider.member(id).map(|m| (m.level, m.deactivated))
        };
        let i = id.clone();
        cx.update(|cx| members.update(cx, |p, cx| p.set_role(i, TeamRole::Admin, cx)));
        let up = wait_for(cx, |_| {
            (level_of(&provider, &id) == Some((MemberLevel::Owner, false))).then_some(())
        })
        .await;
        let i = id.clone();
        cx.update(|cx| members.update(cx, |p, cx| p.set_role(i, TeamRole::Member, cx)));
        let down = wait_for(cx, |_| {
            (level_of(&provider, &id) == Some((MemberLevel::Member, false))).then_some(())
        })
        .await;
        check(
            "level_changes",
            up.and(down).ok_or("level not changed".into()),
        );
        let i = id.clone();
        cx.update(|cx| members.update(cx, |p, cx| p.set_deactivated(i, true, cx)));
        let off = wait_for(cx, |_| {
            (level_of(&provider, &id) == Some((MemberLevel::Member, true))).then_some(())
        })
        .await;
        let i = id.clone();
        cx.update(|cx| members.update(cx, |p, cx| p.set_deactivated(i, false, cx)));
        let on = wait_for(cx, |_| {
            (level_of(&provider, &id) == Some((MemberLevel::Member, false))).then_some(())
        })
        .await;
        check(
            "deactivate_and_reactivate",
            off.and(on).ok_or("not changed".into()),
        );
        // Leave the test member deactivated, so it does not clutter the team.
        let i = id.clone();
        cx.update(|cx| members.update(cx, |p, cx| p.set_deactivated(i, true, cx)));
        wait_for(cx, |_| {
            (level_of(&provider, &id) == Some((MemberLevel::Member, true))).then_some(())
        })
        .await;
    } else {
        check("level_changes", Err("no bot member".into()));
        check("deactivate_and_reactivate", Err("no bot member".into()));
    }

    // The last active 所有者 cannot step down.
    let all = provider.members();
    let owners = all
        .iter()
        .filter(|m| !m.deactivated && TeamRole::of(m, &all) == TeamRole::Owner)
        .count();
    if owners == 1
        && all
            .iter()
            .any(|m| m.id == me.id && TeamRole::of(m, &all) == TeamRole::Owner)
    {
        let reply = provider.set_member_role(&me.id, TeamRole::Member);
        let r = super::widgets::answer(reply).await;
        check(
            "last_owner_kept",
            (r == Err(AdminError::LastOwner))
                .then_some(())
                .ok_or(format!("{r:?}")),
        );
    }

    // 机器: add a machine; it shows in the list with its install command.
    let machine: Option<Entity<MachineForm>> = handle
        .update(cx, |_, window, cx| {
            let form = open_add_machine(services.clone(), window, cx);
            form.update(cx, |f, cx| {
                f.fill(
                    &format!("自测电脑 {stamp}"),
                    super::machines::InstallTarget::Mac,
                    window,
                    cx,
                );
                f.submit(cx);
            });
            form
        })
        .ok();
    let machine_result = match &machine {
        Some(form) => settled(form, cx, |f| f.created().is_some(), |f| f.status().clone()).await,
        None => Err("no window".into()),
    };
    let created = machine
        .as_ref()
        .and_then(|f| cx.update(|cx| f.read(cx).created().cloned()));
    check(
        "machine_credential_and_install_command",
        machine_result.and_then(|_| match &created {
            Some(c)
                if c.install_command.expose().contains(c.credential.expose()) && {
                    c.install_command_linux
                        .expose()
                        .contains(c.credential.expose())
                        && c.machine.labels == ["mac"]
                } =>
            {
                Ok(())
            }
            _ => Err("bad machine answer".into()),
        }),
    );
    let _ = handle.update(cx, |_, window, cx| window.close_all_dialogs(cx));
    let _ = handle.update(cx, |_, window, cx| {
        view.update(cx, |v, cx| v.show(Page::Machines, window, cx));
    });
    let Some(machines) = cx.update(|cx| view.read(cx).machines().cloned()) else {
        return (false, json!({ "ok": false, "error": "machines pane" }));
    };
    let listed = match &created {
        Some(c) => {
            let id = c.machine.id.clone();
            wait_for(cx, |cx| {
                cx.update(|cx| {
                    let m = machines.read(cx);
                    if m.machines().is_some_and(|l| l.iter().any(|x| x.id == id)) {
                        Some(Ok(()))
                    } else if let Status::Failed(t) = m.status() {
                        Some(Err(t.to_string()))
                    } else {
                        if !m.status().busy() {
                            machines.update(cx, |m, cx| m.refresh(cx));
                        }
                        None
                    }
                })
            })
            .await
            .unwrap_or(Err("not listed".into()))
        }
        None => Err("no machine".into()),
    };
    check("machine_listed", listed);

    // A 群's own 提醒 (set from its context menu, `views::nav::notify`):
    // mute and level of the first group, then put them back.
    if let Some(group) = provider.groups().into_iter().next() {
        let before = provider.group_prefs(&group.id);
        let gid = group.id.clone();
        drop(provider.set_group_prefs(&gid, Some(!before.muted), None));
        let muted = wait_for(cx, |_| {
            (provider.group_prefs(&group.id).muted == !before.muted).then_some(())
        })
        .await;
        let target = if before.notify == NotifyLevel::None {
            NotifyLevel::All
        } else {
            NotifyLevel::None
        };
        drop(provider.set_group_prefs(&gid, None, Some(target)));
        let level = wait_for(cx, |_| {
            (provider.group_prefs(&group.id).notify == target).then_some(())
        })
        .await;
        check(
            "group_prefs_change",
            muted.and(level).ok_or("prefs not changed".into()),
        );
        drop(provider.set_group_prefs(&gid, Some(before.muted), Some(before.notify)));
        let restored = wait_for(cx, |_| {
            (provider.group_prefs(&group.id) == before).then_some(())
        })
        .await;
        check(
            "group_prefs_restored",
            restored.ok_or("not restored".into()),
        );
    }
    let followed = provider.followed_topics();
    if let Some(f) = followed.first() {
        let (g, t) = (f.group_id.clone(), f.topic.id.clone());
        provider.set_topic_following(&g, &t, false);
        let gone = wait_for(cx, |_| {
            (!provider.followed_topics().iter().any(|x| x.topic.id == t)).then_some(())
        })
        .await;
        check("unfollow_topic", gone.ok_or("still followed".into()));
        // Follow it again.
        provider.set_topic_following(&g, &t, true);
    }

    // 通用: send diagnostics with a description.
    let Some(about) = cx.update(|cx| view.read(cx).general().cloned()) else {
        return (false, json!({ "ok": false, "error": "general pane" }));
    };
    let _ = handle.update(cx, |_, window, cx| {
        about.update(cx, |a, cx| {
            a.set_description("设置自测：发送诊断", window, cx);
            a.send(window, cx);
        })
    });
    let sent = settled(
        &about,
        cx,
        |a| matches!(a.status(), Status::Done(_)),
        |a| a.status().clone(),
    )
    .await;
    check("diagnostics_sent", sent);

    let _ = handle.update(cx, |_, window, _| window.remove_window());
    let ok = checks.values().all(|v| v == &Value::Bool(true));
    (
        ok,
        json!({
            "ok": ok,
            "provider": if live { "chat-core" } else { "fake" },
            "checks": checks,
            "errors": errors,
        }),
    )
}

fn open_bot(
    handle: &AnyWindowHandle,
    services: &Services,
    name: &str,
    runtime: Option<&str>,
    cx: &mut AsyncApp,
) -> Option<Entity<BotForm>> {
    handle
        .update(cx, |_, window, cx| {
            let form = open_add_bot(services.clone(), window, cx);
            form.update(cx, |f, cx| {
                f.fill(name, runtime, window, cx);
                f.submit(cx);
            });
            form
        })
        .ok()
}

// --- screenshot scenes (selftest/scenes.rs) ---

/// The settings window on `page`, for a scene: it never saves this Mac's
/// settings.
fn open_page(
    services: Services,
    page: Page,
    cx: &mut App,
) -> Result<(AnyWindowHandle, Entity<SettingsView>), String> {
    super::prefs::stop_saving();
    super::open_window(services, page, false, cx)
}

macro_rules! scene_opener {
    ($name:ident, $page:expr) => {
        pub fn $name(
            services: Services,
            _content: gpui::Size<gpui::Pixels>,
            cx: &mut App,
        ) -> Result<AnyWindowHandle, String> {
            open_page(services, $page, cx).map(|(h, _)| h)
        }
    };
}

scene_opener!(open_profile, Page::Account);
scene_opener!(open_machines, Page::Machines);
scene_opener!(open_notifications, Page::Notifications);

// 成员 and 团队约定 are pages of 团队管理 (`open_page` in `views/settings/mod.rs` sends
// them there), so their scenes open that window: the Settings window has no such tab.

/// 团队管理 › 团队约定.
pub fn open_memory(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    crate::views::admin::scenes::open_memory_for_scene(services, cx).map(|(h, _, _)| h)
}

/// 团队约定 scrolled to its end: the kind groups and 已停用.
pub fn open_memory_end(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, _, scroll) = crate::views::admin::scenes::open_memory_for_scene(services, cx)?;
    after_fit(handle, cx, move |window, _| {
        scroll.scroll_to_bottom();
        window.refresh();
    });
    Ok(handle)
}

fn open_memory_sheet(
    edit: bool,
    services: Services,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, board, _) = crate::views::admin::scenes::open_memory_for_scene(services, cx)?;
    after_fit(handle, cx, move |window, cx| {
        board.update(cx, |b, cx| b.open_for_scene(edit, window, cx));
    });
    Ok(handle)
}

/// 团队约定 with the 记一条 sheet open.
pub fn open_memory_add(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_memory_sheet(false, services, cx)
}

/// 我的偏好 (我的约定 when one person uses the server).
pub fn open_mine(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_page(services, Page::Mine, cx).map(|(h, _)| h)
}

/// 我的偏好 (or 我的约定) with the 记一条 sheet open.
pub fn open_mine_add(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Mine, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(board) = view.read(cx).mine().cloned() {
            board.update(cx, |b, cx| b.open_for_scene(false, window, cx));
        }
    });
    Ok(handle)
}

/// 团队约定 with the 编辑 sheet of the newest convention open.
pub fn open_memory_edit(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_memory_sheet(true, services, cx)
}
/// 通用 after 检查更新 (the version row says 已是最新版本), so it differs
/// from `settings-general`.
pub fn open_about(
    services: Services,
    content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    crate::updater::preview::open_up_to_date(services, content, cx)
}

/// 快捷键: the menus' key bindings must exist, as in the app.
pub fn open_shortcuts(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    static BOUND: std::sync::Once = std::sync::Once::new();
    let mut first = false;
    BOUND.call_once(|| first = true);
    if first {
        crate::app::install_menus_and_actions(services.clone(), cx);
    }
    open_page(services, Page::Shortcuts, cx).map(|(h, _)| h)
}

/// Runs `f` on the window once it has taken its pane's height, as a sheet
/// opened by a click finds it.
pub(crate) fn after_fit(
    handle: AnyWindowHandle,
    cx: &mut App,
    f: impl FnOnce(&mut gpui::Window, &mut App) + 'static,
) {
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(60))
            .await;
        let _ = handle.update(cx, |_, window, cx| f(window, cx));
    })
    .detach();
}

/// A pane scrolled to its end after its first layout.
pub(crate) fn open_end(
    services: Services,
    page: Page,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, page, cx)?;
    handle
        .update(cx, |_, window, _| {
            window.on_next_frame(move |_, cx| view.read(cx).scroll_to_end());
        })
        .map_err(|e| e.to_string())?;
    Ok(handle)
}

/// 通用 scrolled to 模型 (drawn here as before it moved to 团队管理): the front desk's model and
/// the team's model per runtime.
pub fn open_models(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::General, cx)?;
    // Once the window has its height: the 模型 header stays at the top of the pane, in
    // light and dark alike, however long the sections above it turn out.
    after_fit(handle, cx, move |window, cx| {
        if let Some(general) = view.read(cx).general().cloned() {
            let scroll = view.read(cx).scroll_handle();
            general.update(cx, |g, cx| g.show_models_at_top(scroll, window, cx));
        }
    });
    Ok(handle)
}

/// 通知 with its lower groups at work: 每日摘要 and 勿扰 on (the pane fits
/// the window, so "the end" is these groups in use, not a scroll).
pub fn open_notifications_end(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Notifications, cx)?;
    after_fit(handle, cx, move |_, cx| {
        if let Some(page) = view.read(cx).notifications().cloned() {
            page.update(cx, |p, cx| {
                p.change(
                    |p| {
                        p.digest_at = Some(crate::data::NotifyPreferences::DIGEST_DEFAULT);
                        p.quiet_enabled = true;
                    },
                    cx,
                )
            });
        }
        // The pane is taller than the window: show its end (勿扰).
        view.read(cx).scroll_to_end();
    });
    Ok(handle)
}

/// [`open_notifications_end`] after ⇧Tab from the window root: the focus ring on the pane's
/// last tab stop (到). The key comes after 勿扰 is on: pressed with the first frame, it
/// found 开启勿扰 as the last stop, because 从 and 到 were still off.
pub fn open_notifications_focus_last(
    services: Services,
    content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let handle = open_notifications_end(services, content, cx)?;
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(180))
            .await;
        let _ = handle.update(cx, |_, window, cx| {
            if let Ok(stroke) = gpui::Keystroke::parse("shift-tab") {
                window.dispatch_keystroke(stroke, cx);
            }
        });
    })
    .detach();
    Ok(handle)
}

/// 通用 › AI 服务 after 测试连接 with the saved DeepSeek key: 连接正常.
pub fn open_ai_service(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::General, cx)?;
    handle
        .update(cx, |_, window, cx| {
            if let Some(general) = view.read(cx).general().cloned() {
                general.update(cx, |g, cx| g.show_ai_here(window, cx));
            }
        })
        .map_err(|e| e.to_string())?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(general) = view.read(cx).general().cloned() {
            // The section's header at the top of the pane: the answer and the buttons are
            // under the fold otherwise.
            let scroll = view.read(cx).scroll_handle();
            general.update(cx, |g, cx| g.show_ai_at_top(scroll, window, cx));
            // The panel reads the saved service when it is first drawn; 测试连接 needs it.
            after_fit(handle, cx, move |_, cx| {
                if let Some(ai) = general.read(cx).ai_service().cloned() {
                    ai.update(cx, |p, cx| p.test(cx));
                }
            });
        }
    });
    Ok(handle)
}

/// 通用 › AI 服务 switched to OpenAI 兼容 with a key the provider refuses: the
/// 连接失败 Alert with the provider's words.
pub fn open_ai_service_failed(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::General, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(general) = view.read(cx).general().cloned() {
            let scroll = view.read(cx).scroll_handle();
            general.update(cx, |g, cx| g.show_ai_at_top(scroll, window, cx));
            // The panel reads the saved service when it is first drawn: the draft goes in
            // after that, or the saved values would replace it.
            after_fit(handle, cx, move |window, cx| {
                if let Some(ai) = general.read(cx).ai_service().cloned() {
                    ai.update(cx, |p, cx| {
                        p.pick(crate::data::AiProviderKind::OpenaiCompatible, window, cx);
                        p.fill_for_test(
                            "qwen-turbo",
                            "https://dashscope.aliyuncs.com/compatible-mode/v1",
                            "sk-bad-0000-test",
                            window,
                            cx,
                        );
                        p.test(cx);
                    });
                }
            });
        }
    });
    Ok(handle)
}

/// The 编辑资料 sheet over 账号.
pub fn open_edit_profile(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_edit(account, window, cx);
        }
    });
    Ok(handle)
}

/// The 设置登录邮箱 sheet, empty.
pub fn open_email(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_email_sheet(account, window, cx);
        }
    });
    Ok(handle)
}

/// The 设置登录邮箱 sheet while the code is being sent: the spinner.
pub fn open_email_sending(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_email_sheet(account.clone(), window, cx);
            account.update(cx, |p, cx| p.preview_email_sending(window, cx));
        }
    });
    Ok(handle)
}

/// The 设置登录邮箱 sheet after 发送验证码 to a long address.
pub fn open_email_code(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_email_sheet(account.clone(), window, cx);
            account.update(cx, |p, cx| {
                p.preview_email_sent("example.longname@example.com", window, cx)
            });
        }
    });
    Ok(handle)
}

/// The code step of the 设置登录邮箱 sheet while 重新发送 is on its way.
pub fn open_email_resending(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_email_sheet(account.clone(), window, cx);
            account.update(cx, |p, cx| {
                p.preview_email_sent("example.longname@example.com", window, cx);
                p.preview_email_resending(cx);
            });
        }
    });
    Ok(handle)
}

/// The code step of the 设置登录邮箱 sheet right after a code went out again.
pub fn open_email_resent(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_email_sheet(account.clone(), window, cx);
            account.update(cx, |p, cx| {
                p.preview_email_sent("example.longname@example.com", window, cx);
                p.preview_email_resent(cx);
            });
        }
    });
    Ok(handle)
}

/// The 用手机扫码登录 sheet with a QR code waiting for the phone.
pub fn open_phone_qr(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        let Some(phone) = view.read(cx).account().map(|a| a.read(cx).phone().clone()) else {
            return;
        };
        super::account_phone::PhoneSignIn::open_qr_sheet(phone.clone(), window, cx);
        phone.update(cx, |p, cx| {
            p.preview_offer(
                crate::data::PhoneOffer {
                    id: "offer".into(),
                    code: "7K2M-9QPX".into(),
                    qr_text: "tc-sign-in:7K2M-9QPX?server=https%3A%2F%2Fchat.example.com".into(),
                    expires_at: 0,
                },
                crate::data::PhoneOfferState::Waiting,
                cx,
            )
        });
    });
    Ok(handle)
}

/// The 输入手机上的码 sheet.
pub fn open_phone_code(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(phone) = view.read(cx).account().map(|a| a.read(cx).phone().clone()) {
            super::account_phone::PhoneSignIn::open_code_sheet(phone, window, cx);
        }
    });
    Ok(handle)
}

/// The 编辑资料 sheet after 完成 with an empty name: the field error.
pub fn open_profile_error(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::open_edit(account.clone(), window, cx);
            account.update(cx, |p, cx| {
                p.set_values(" ", "", window, cx);
                p.save(window, cx);
            });
        }
    });
    Ok(handle)
}

/// The 退出登录 alert over 账号.
pub fn open_sign_out(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    after_fit(handle, cx, move |window, cx| {
        if let Some(account) = view.read(cx).account().cloned() {
            AccountPage::confirm_sign_out(account, window, cx);
        }
    });
    Ok(handle)
}

/// 账号 with a device selected and its sign-out alert open.
pub fn open_device_remove(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    let account = view
        .read(cx)
        .account()
        .cloned()
        .ok_or_else(|| "account pane".to_string())?;
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(120))
            .await;
        // The list loads off the UI thread.
        let id = wait_for(cx, |cx| {
            cx.update(|cx| {
                account
                    .read(cx)
                    .devices()
                    .map(|list| list.iter().find(|d| !d.this_mac).map(|d| d.id.clone()))
            })
        })
        .await
        .flatten();
        let _ = handle.update(cx, |_, window, cx| {
            account.update(cx, |a, cx| a.select_device(id, cx));
            AccountPage::confirm_remove_device(account.clone(), window, cx);
        });
    })
    .detach();
    Ok(handle)
}

/// 账号 with the alert before 移除登录邮箱 open.
pub fn open_email_remove(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    let Some(account) = view.read(cx).account().cloned() else {
        return Err("account pane".into());
    };
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(120))
            .await;
        // The email loads off the UI thread.
        wait_for(cx, |cx| {
            cx.update(|cx| account.read(cx).has_email().then_some(()))
        })
        .await;
        let _ = handle.update(cx, |_, window, cx| {
            AccountPage::confirm_remove_email(account.clone(), window, cx);
        });
    })
    .detach();
    Ok(handle)
}

/// 成员 with the 添加 AI 成员 sheet working on the team's computers, whose list did not
/// load: the Alert with 重试 over the rows.
pub fn open_bot_dialog_machines_failed(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| f.fill("发布巡检", Some(""), w, cx));
            // After the sample team's list came in.
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let _ = form.update(cx, |f, cx| f.show_machines_failed(cx));
            })
            .detach();
        },
        cx,
    )
}

// --- v14/t4 lists ---

/// 账号 with 登录的设备 failed to load: the Alert with 重试.
pub fn open_devices_failed(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Account, cx)?;
    let account = view
        .read(cx)
        .account()
        .cloned()
        .ok_or_else(|| "account pane".to_string())?;
    cx.spawn(async move |cx| {
        // After the first load, so it does not replace the state.
        wait_for(cx, |cx| {
            cx.update(|cx| account.read(cx).devices().map(|_| ()))
        })
        .await;
        cx.update(|cx| {
            account.update(cx, |a, cx| {
                a.preview_devices_failed(crate::copy::settings::ERROR_OFFLINE, cx)
            })
        });
    })
    .detach();
    Ok(handle)
}

/// 机器 while the list loads: skeleton rows at the row height.
pub fn open_machines_loading(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let (handle, view) = open_page(services, Page::Machines, cx)?;
    let machines = view
        .read(cx)
        .machines()
        .cloned()
        .ok_or_else(|| "machines pane".to_string())?;
    cx.spawn(async move |cx| {
        wait_for(cx, |cx| {
            cx.update(|cx| machines.read(cx).machines().map(|_| ()))
        })
        .await;
        cx.update(|cx| machines.update(cx, |m, cx| m.preview_loading(cx)));
    })
    .detach();
    Ok(handle)
}

// --- end v14/t4 lists ---

/// The longest member name and the longest 岗位 of the seeded members: the
/// worst values a sheet field can hold.
fn longest_member(services: &Services) -> (String, String) {
    let members = services.provider.members();
    let longest = |it: &mut dyn Iterator<Item = String>| {
        it.max_by_key(|s| s.chars().count()).unwrap_or_default()
    };
    (
        longest(&mut members.iter().map(|m| m.name.clone())),
        longest(&mut members.iter().filter_map(|m| m.role.clone())),
    )
}

/// 团队管理 › 成员, where a member's own AI member shows 你的 on its row.
fn open_own_members(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    crate::views::admin::scenes::open_for_scene(
        services,
        crate::views::admin::AdminPage::Members,
        cx,
    )
}

/// A settings pane with one of its sheets open, for a scene.
fn open_with_dialog(
    services: Services,
    page: Page,
    open: fn(Services, &mut gpui::Window, &mut App),
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    // The sheets of 成员 open over 团队管理 › 成员, where their buttons are.
    let handle = if page == Page::Members {
        crate::views::admin::scenes::open_for_scene(
            services.clone(),
            crate::views::admin::AdminPage::Members,
            cx,
        )?
    } else {
        open_page(services.clone(), page, cx)?.0
    };
    after_fit(handle, cx, move |window, cx| open(services, window, cx));
    Ok(handle)
}

/// 成员 with the 邀请成员 sheet open.
pub fn open_invite_dialog(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            // Worst data: the longest name and 岗位 of the seeded members
            // in the fields (review 3 C1-12).
            let worst = crate::selftest::worst_case().then(|| longest_member(&s));
            let form = super::members::open_invite(s, w, cx);
            if let Some((name, role)) = worst {
                form.update(cx, |f, cx| {
                    f.fill(&name, w, cx);
                    f.fill_role(&role, w, cx);
                });
            }
        },
        cx,
    )
}

/// 成员 with the 添加 AI 成员 sheet open.
pub fn open_bot_dialog(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let worst = crate::selftest::worst_case().then(|| longest_member(&s).0);
            let form = super::members::open_add_bot(s, w, cx);
            if let Some(name) = worst {
                form.update(cx, |f, cx| f.fill(&name, Some(""), w, cx));
            }
        },
        cx,
    )
}

/// 成员 with the 添加 AI 成员 sheet open and a name the roster does not
/// know: the grid selects the first look no member uses.
pub fn open_bot_dialog_new_name(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| f.fill("发布巡检", Some(""), w, cx));
            // The grid is the end of the form, under the fold.
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let _ = form.update(cx, |f, cx| f.scroll_to_end(cx));
            })
            .detach();
        },
        cx,
    )
}

/// 成员 with the 添加 AI 成员 sheet set to work on the team's computers: the 运行方式 menu is
/// open on what the computers report by name, the ones not signed in marked.
pub fn open_bot_dialog_runner(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let handle = open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| {
                f.fill("发布巡检", Some(""), w, cx);
                // The computer that reports a tool signed out.
                f.pick_machine(Some("mc-mini".into()), w, cx);
            });
        },
        cx,
    )?;
    click_when_drawn(handle, (668., 483.), gpui::MouseButton::Left, cx)?;
    Ok(handle)
}

/// 成员 with the 添加 AI 成员 sheet and a tool that is not signed in picked: the line under
/// 运行方式 says what that means.
pub fn open_bot_dialog_runner_signed_out(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| {
                f.fill("发布巡检", Some("codex"), w, cx);
                f.pick_machine(Some("mc-mini".into()), w, cx);
            });
        },
        cx,
    )
}

/// 成员 with the 添加 AI 成员 sheet of a team that has no computer yet: one line says
/// so, with the way to the 电脑 page.
pub fn open_bot_dialog_no_computer(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| {
                f.fill("发布巡检", Some(""), w, cx);
                f.preview_no_computers(cx);
            });
        },
        cx,
    )
}

/// 成员 with the look sheet of the first AI member open.
pub fn open_character_dialog(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            // Without the character pack there is no look sheet: 成员 alone.
            let bot = s.provider.members().into_iter().find(|m| m.is_bot());
            if let Some(bot) = bot.filter(|_| crate::characters::available()) {
                super::members::open_character(s, &bot, w, cx);
            }
        },
        cx,
    )
}

/// 成员 with the edit sheet of the first AI member open.
pub fn open_edit_bot_dialog(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let bot = s.provider.members().into_iter().find(|m| m.is_bot());
            if let Some(bot) = bot {
                super::members::open_edit_bot(s, &bot, w, cx);
            }
        },
        cx,
    )
}

/// The main window with an AI member's 常用设置 sheet (its computer) open, as its entries
/// open it.
pub fn open_bot_quick_dialog(
    services: Services,
    content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let handle = crate::selftest::scenes::open_main(services.clone(), content, cx)?;
    after_fit(handle, cx, move |window, cx| {
        let bot = services.provider.members().into_iter().find(|m| m.is_bot());
        if let Some(bot) = bot {
            super::bot_quick::open_bot_quick(services, &bot, window, cx);
        }
    });
    Ok(handle)
}

/// The main window with a right-click on an AI member's avatar in the open 群: the message
/// menu with 更换 … 的电脑… at its end. `TC_CLICK=x,y` moves the click while you look for
/// the spot.
pub fn open_bot_quick_avatar_menu(
    services: Services,
    content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    let handle = crate::selftest::scenes::open_main(services, content, cx)?;
    click_when_drawn(handle, (304., 512.), gpui::MouseButton::Right, cx)?;
    Ok(handle)
}

/// Opens the first 话题 whose first message an AI member wrote, so its avatar is the first
/// in the timeline.
pub fn open_topic_led_by_bot(services: &Services, cx: &mut App) {
    let bots: Vec<String> = services
        .provider
        .members()
        .into_iter()
        .filter(|m| m.is_bot())
        .map(|m| m.id)
        .collect();
    for group in services.provider.groups() {
        for topic in services.provider.topics(&group.id) {
            if topic.id == crate::fake::LONG_TOPIC {
                continue;
            }
            let window = services.provider.messages(&group.id, &topic.id, 50);
            let first = window.messages.first();
            if first.is_some_and(|m| bots.contains(&m.author_id)) {
                let (g, t) = (group.id.clone(), topic.id.clone());
                services.nav.update(cx, |nav, cx| nav.open_topic(g, t, cx));
                return;
            }
        }
    }
}

/// Clicks `at` (window points, or `TC_CLICK=x,y`) with `button` once the window has
/// drawn a few frames (the real pointer does not move).
pub fn click_when_drawn(
    handle: AnyWindowHandle,
    at: (f32, f32),
    button: gpui::MouseButton,
    cx: &mut App,
) -> Result<(), String> {
    let at = std::env::var("TC_CLICK")
        .ok()
        .and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        })
        .unwrap_or(at);
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(300))
            .await;
        let _ = handle.update(cx, |_, window, cx| {
            let position = gpui::point(gpui::px(at.0), gpui::px(at.1));
            let modifiers = gpui::Modifiers::default();
            window.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers,
                }),
                cx,
            );
            window.dispatch_event(
                gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                    button,
                    position,
                    modifiers,
                    click_count: 1,
                }),
                cx,
            );
            window.refresh();
        });
    })
    .detach();
    Ok(())
}

/// 机器 with the 添加电脑 sheet open.
pub fn open_machine_dialog(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            super::machines::open_add_machine(s, w, cx);
        },
        cx,
    )
}

/// 机器 with 添加电脑 opened from the 我的电脑 header: 谁用这台电脑 starts on 只有我.
pub fn open_machine_dialog_mine(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            super::machines::open_add_machine_as(s, true, w, cx);
        },
        cx,
    )
}

/// 机器 with 同时做几件事… open on the first computer.
pub fn open_machine_parallel(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            // Set to 6 in the app on a computer whose older daemon keeps to its own 2.
            let m = crate::data::MachineInfo {
                id: "m-parallel".into(),
                name: "办公室 Mac mini".into(),
                connected: true,
                max_parallel_runs: Some(2),
                parallel_runs: Some(6),
                ..Default::default()
            };
            let after: super::machine_actions::After = std::rc::Rc::new(|_, _| {});
            super::machine_actions::open_parallel(s, &m, after, w, cx);
        },
        cx,
    )
}

/// 机器 after 添加电脑 succeeded: the one-time sheet with the system picker on Windows and
/// that system's install command.
pub fn open_machine_created(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            let form = super::machines::open_add_machine(s, w, cx);
            form.update(cx, |form, cx| {
                form.fill(
                    "会议室的电脑",
                    super::machines::InstallTarget::Windows,
                    w,
                    cx,
                );
                form.submit(cx);
                form.set_target(super::machines::InstallTarget::Windows, cx);
            });
        },
        cx,
    )
}

// --- usable R5: 电脑 with ownership (design-roles 3.9) ---

/// The computer of the role views that is mine (this one).
fn my_computer(services: &Services) -> Option<crate::data::MachineInfo> {
    let me = super::my_id(services);
    let list = futures::executor::block_on(services.provider.machines())
        .ok()?
        .ok()?;
    list.into_iter()
        .find(|m| m.ownership(me.as_deref()) == crate::data::Ownership::Mine)
}

/// The first team computer of the role views.
fn team_computer(services: &Services) -> Option<crate::data::MachineInfo> {
    let list = futures::executor::block_on(services.provider.machines())
        .ok()?
        .ok()?;
    list.into_iter().find(|m| m.owner_id.is_none())
}

fn noop_after() -> super::machine_actions::After {
    std::rc::Rc::new(|_, _| {})
}

/// 电脑 with the 用这台电脑 screen (机 3.1): the AI members act here with my permissions and
/// my own Claude Code and Codex settings come along.
pub fn open_computers_use_this(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            let alone = super::solo(&s);
            super::machine_actions::open_use_this(alone, |_| {}, w, cx)
        },
        cx,
    )
}

/// 电脑 › my computer › 在这里做的事…: Jojo checked with my code folder.
pub fn open_computers_my_bots(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            if let Some(m) = my_computer(&s) {
                super::machine_actions::open_my_bots(s, &m, noop_after(), w, cx);
            }
        },
        cx,
    )
}

/// 电脑 › this computer › 不再用这台电脑… (机 1.6).
pub fn open_computers_stop_this(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| super::machine_actions::confirm_stop_this(s, noop_after(), w, cx),
        cx,
    )
}

/// 电脑 › a team computer › 改成我的电脑 (an admin).
pub fn open_computers_to_mine(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            if let Some(m) = team_computer(&s) {
                super::machine_actions::confirm_owner(s, &m, true, noop_after(), w, cx);
            }
        },
        cx,
    )
}

/// 电脑 › my computer › 改名….
pub fn open_computers_rename(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            if let Some(m) = my_computer(&s) {
                super::machine_actions::open_rename(s, &m, noop_after(), w, cx);
            }
        },
        cx,
    )
}

/// 电脑 › my computer › 用途说明….
pub fn open_computers_note(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            if let Some(m) = my_computer(&s) {
                super::machine_actions::open_note(s, &m, noop_after(), w, cx);
            }
        },
        cx,
    )
}

/// 电脑 › 添加电脑 as an admin in a team: the system and 谁用这台电脑.
pub fn open_computers_add_admin(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            let form = super::machines::open_add_machine(s, w, cx);
            form.update(cx, |form, cx| {
                form.fill("构建服务器", super::machines::InstallTarget::Linux, w, cx);
                form.set_only_me(false, cx);
            });
        },
        cx,
    )
}

/// 电脑 › 添加电脑 done for a Linux computer (机 1.8): its own command.
pub fn open_computers_added_linux(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            let form = super::machines::open_add_machine(s, w, cx);
            form.update(cx, |form, cx| {
                form.fill("家里的服务器", super::machines::InstallTarget::Linux, w, cx);
                form.submit(cx);
            });
        },
        cx,
    )
}

/// 添加 AI 成员 after 用这台电脑: this computer (mine) is picked, with the line that says only
/// my work is done there.
pub fn open_add_ai_on_my_computer(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| f.fill("小测", Some("claude"), w, cx));
        },
        cx,
    )
}

/// 编辑 Forge, who is on 陈晨's own computer: the computer shown, not offered, and why.
pub fn open_edit_ai_pinned_elsewhere(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            if let Some(bot) = s.provider.member("m-coder") {
                super::members::open_edit_bot(s, &bot, w, cx);
            }
        },
        cx,
    )
}

// --- usable: a member's own AI member (design-personal-ai 3.1, 3.2, 3.5) ---

/// 添加 AI 成员 as a member who is not an admin: his own, on his own computers only.
pub fn open_add_own_ai(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| f.fill("小助手", Some("claude"), w, cx));
        },
        cx,
    )
}

/// The same with no computer of my own: the sheet says so and offers to add one.
fn remove_my_computers(services: &Services, _: &mut App) {
    for id in ["mc-air", "mc-home"] {
        // The fake answers at once; the reply is not needed.
        drop(services.provider.remove_machine(id));
    }
}

/// 成员 as a member with an AI member of his own: its row says 你的 and has ⋯, and 添加 AI 成员
/// is off with why.
fn add_my_own_ai(services: &Services, _: &mut App) {
    let runner = crate::data::RunnerSetup {
        runtime: "claude".into(),
        machine_id: Some("mc-air".into()),
        ..Default::default()
    };
    drop(services.provider.create_bot_member_for(
        "小助手".into(),
        Some("前端助手".into()),
        Some(crate::characters::CharacterId::O05),
        Some(runner),
        None,
    ));
}

/// 添加 AI 成员 as an admin, for 陈晨: only 陈晨's computers.
pub fn open_add_ai_for_person(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Members,
        |s, w, cx| {
            let form = super::members::open_add_bot(s, w, cx);
            form.update(cx, |f, cx| {
                f.fill("陈晨的助手", Some("claude"), w, cx);
                f.set_owner(Some("m-chenchen".into()), cx);
            });
        },
        cx,
    )
}

/// 添加电脑 as an admin, for 小王: his own computer.
pub fn open_computers_add_for_person(
    services: Services,
    _content: gpui::Size<gpui::Pixels>,
    cx: &mut App,
) -> Result<AnyWindowHandle, String> {
    open_with_dialog(
        services,
        Page::Machines,
        |s, w, cx| {
            let form = super::machines::open_add_machine(s, w, cx);
            form.update(cx, |form, cx| {
                form.fill("小王的电脑", super::machines::InstallTarget::Linux, w, cx);
                form.set_for_person("m-xiaowang".into(), cx);
            });
        },
        cx,
    )
}

pub const OWN_AI_SCENES: &[Scene] = &[
    Scene {
        name: "own-ai-add",
        about: "添加 AI 成员 as a 普通成员: his own, no 工作方式 choice, only his computers",
        start: Start::Roles(crate::fake::RoleView::Member),
        setup: |_, _| {},
        open: open_add_own_ai,
    },
    Scene {
        name: "own-ai-add-no-computer",
        about: "添加 AI 成员 as a 普通成员 with no computer of his own: why, and 添加电脑",
        start: Start::Roles(crate::fake::RoleView::Member),
        setup: remove_my_computers,
        open: open_add_own_ai,
    },
    Scene {
        name: "own-ai-members",
        about: "成员 as a 普通成员 with his own AI member: 你的 on its row, ⋯, and 添加 AI 成员 off with why",
        start: Start::Roles(crate::fake::RoleView::Member),
        setup: add_my_own_ai,
        open: open_own_members,
    },
    Scene {
        name: "own-ai-admin-for-person",
        about: "添加 AI 成员 as a 管理员 with 归谁 = 陈晨: only 陈晨's computers",
        start: Start::Roles(crate::fake::RoleView::Admin),
        setup: |_, _| {},
        open: open_add_ai_for_person,
    },
    Scene {
        name: "own-ai-admin-add-computer",
        about: "添加电脑 as a 管理员 with 谁用这台电脑 = 小王",
        start: Start::Roles(crate::fake::RoleView::Admin),
        setup: |_, _| {},
        open: open_computers_add_for_person,
    },
];

/// The R5 scenes: a role view each (`fake::RoleView`).
macro_rules! computers_scene {
    ($name:literal, $about:literal, $view:ident, $open:expr) => {
        Scene {
            name: $name,
            about: $about,
            start: Start::Roles(crate::fake::RoleView::$view),
            setup: |_, _| {},
            open: $open,
        }
    };
}

pub const COMPUTER_SCENES: &[Scene] = &[
    computers_scene!(
        "computers-alone",
        "Settings: 电脑 for one person alone: one list, no 团队 or 我的",
        Alone,
        open_machines
    ),
    computers_scene!(
        "computers-member",
        "Settings: 电脑 as a 普通成员: 我的电脑 (this one, an offline one), 团队的电脑 cut down, 同事的电脑",
        Member,
        open_machines
    ),
    computers_scene!(
        "computers-admin",
        "Settings: 电脑 as a 管理员: 我的电脑, 团队的电脑 in full, 同事的电脑",
        Admin,
        open_machines
    ),
    computers_scene!(
        "computers-use-this",
        "Settings: 电脑 › 用这台电脑: what it means first (permissions, own Claude Code and Codex settings)",
        Member,
        open_computers_use_this
    ),
    computers_scene!(
        "computers-my-bots",
        "Settings: 电脑 › my computer › 在这里做的事…: Jojo checked with its code folder",
        Member,
        open_computers_my_bots
    ),
    computers_scene!(
        "computers-rename",
        "Settings: 电脑 › my computer › 改名…",
        Member,
        open_computers_rename
    ),
    computers_scene!(
        "computers-note",
        "Settings: 电脑 › my computer › 用途说明…",
        Member,
        open_computers_note
    ),
    computers_scene!(
        "computers-stop-this",
        "Settings: 电脑 › this computer › 不再用这台电脑…",
        Member,
        open_computers_stop_this
    ),
    computers_scene!(
        "computers-to-mine",
        "Settings: 电脑 › a team computer › 改成我的电脑 as a 管理员",
        Admin,
        open_computers_to_mine
    ),
    computers_scene!(
        "computers-add-admin",
        "Settings: 电脑 › 添加电脑 as a 管理员: the system and 谁用这台电脑",
        Admin,
        open_computers_add_admin
    ),
    computers_scene!(
        "computers-added-linux",
        "Settings: 电脑 › 添加电脑 done for a Linux computer: its own install command",
        Member,
        open_computers_added_linux
    ),
    computers_scene!(
        "computers-add-ai-mine",
        "Settings: 添加 AI 成员 as a 管理员 after 用这台电脑: this computer picked, only my work there",
        Admin,
        open_add_ai_on_my_computer
    ),
    computers_scene!(
        "computers-ai-pinned-elsewhere",
        "Settings: 编辑 Forge, placed on 陈晨's own computer: shown, not offered, and why",
        Admin,
        open_edit_ai_pinned_elsewhere
    ),
];

// --- end usable R5 ---

// --- v12/settings track: the scenes of the new panes and their sheets ---

use crate::selftest::scenes::{Scene, Start};

pub const SCENES: &[Scene] = &[
    Scene {
        name: "roles-account-member",
        about: "Settings: 账号 as a 普通成员: the 身份 after the 岗位",
        start: Start::Roles(crate::fake::RoleView::Member),
        setup: |_, _| {},
        open: open_profile,
    },
    Scene {
        name: "settings-general",
        about: "Settings: 通用 (启动时, 登录时启动, 菜单栏里显示, 声音, version, developer view)",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: crate::updater::preview::open_idle,
    },
    Scene {
        name: "settings-shortcuts",
        about: "Settings: 快捷键, the menus' shortcuts",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_shortcuts,
    },
    Scene {
        name: "settings-edit-profile",
        about: "Settings: the 编辑资料 sheet over 账号",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_edit_profile,
    },
    Scene {
        name: "settings-email",
        about: "Settings: the 设置登录邮箱 sheet before 发送验证码",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email,
    },
    Scene {
        name: "settings-email-sending",
        about: "Settings: the 设置登录邮箱 sheet while 发送验证码 is on its way",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email_sending,
    },
    Scene {
        name: "settings-email-code",
        about: "Settings: the 设置登录邮箱 sheet with the code slots after 发送验证码",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email_code,
    },
    Scene {
        name: "settings-email-resending",
        about: "Settings: the 设置登录邮箱 code step while 重新发送 is on its way",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email_resending,
    },
    Scene {
        name: "settings-email-resent",
        about: "Settings: the 设置登录邮箱 code step after 重新发送: the sent line and the wait",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email_resent,
    },
    Scene {
        name: "settings-phone-qr",
        about: "Settings: the 用手机扫码登录 sheet with the QR code",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_phone_qr,
    },
    Scene {
        name: "settings-phone-code",
        about: "Settings: the 输入手机上的码 sheet",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_phone_code,
    },
    Scene {
        name: "settings-sign-out",
        about: "Settings: the 退出登录 alert with its checkbox",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_sign_out,
    },
    Scene {
        name: "settings-device-remove",
        about: "Settings: a device selected and its sign-out alert",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_device_remove,
    },
    Scene {
        name: "settings-email-remove",
        about: "Settings: the alert before 移除登录邮箱",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_email_remove,
    },
    Scene {
        name: "settings-add-bot-machines-failed",
        about: "Settings: the add-bot dialog when the team's computers did not load: the Alert with 重试",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_bot_dialog_machines_failed,
    },
    // --- v12/fx-overlays ---
    Scene {
        name: "update-ready",
        about: "The 重启安装 sheet over the main window once a downloaded update is ready",
        start: Start::SignedIn,
        setup: crate::selftest::scenes::open_first_topic,
        open: crate::updater::preview::open_ready,
    },
    // --- end v12/fx-overlays ---
    // --- v14/t4 lists ---
    Scene {
        name: "settings-devices-failed",
        about: "Settings: 账号 when 登录的设备 failed to load: the Alert with 重试",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_devices_failed,
    },
    Scene {
        name: "settings-machine-created",
        about: "机器 › 添加电脑 done: the system picker (Mac 或 Linux / Windows) and the Windows install command",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_machine_created,
    },
    Scene {
        name: "settings-machines-loading",
        about: "Settings: 机器 while the list loads: skeleton rows",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_machines_loading,
    },
    Scene {
        name: "settings-add-bot-runner-signed-out",
        about: "Settings: the add-bot dialog with a tool that is not signed in picked: the line under 运行方式",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_bot_dialog_runner_signed_out,
    },
    Scene {
        name: "settings-add-machine-mine",
        about: "Settings: 添加电脑 from the 我的电脑 header: 谁用这台电脑 starts on 只有我",
        start: Start::SignedIn,
        setup: |_, _| {},
        open: open_machine_dialog_mine,
    },
    // --- end v14/t4 lists ---
];

// --- end v12/settings track ---

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_codes_are_checked() {
        assert!(invite_code_shape("ABCD-EFGH"));
        assert!(invite_code_shape("ABCD-EFGH-1234"));
        assert!(!invite_code_shape("ABCDEFGH"));
        assert!(!invite_code_shape("ABC-EFGH"));
        assert!(!invite_code_shape("ABC-EFGH-1234"));
    }
}
