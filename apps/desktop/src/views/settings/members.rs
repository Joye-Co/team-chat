//! 成员 (COMPLETENESS 2.19): section 成员 (count, description, a filter,
//! `添加 AI 成员…` and `邀请成员…` in its header) lists the active members
//! with a 级别 select (owners) and "⋯"; section 已停用 holds deactivated
//! members with a badge and "⋯" › 恢复; section 默认规则 holds the
//! approval rules for AI members. Members who are not owners see it all
//! read-only.

use gpui::{
    App, AppContext as _, Context, ElementId, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Disableable as _, WindowExt as _,
    button::Button,
    clipboard::Clipboard,
    input::{InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    popover::Popover,
};

use super::{
    i_am_owner,
    widgets::{self, Status, answer},
};
use crate::views::nav::dialogs::{
    form_field_width, sheet_form, sheet_form_row, sheet_form_row_wrap,
};
use crate::{
    app::{Changes, Services},
    characters::{self, CharacterId, CharacterStatus},
    copy::{common, fill, settings as s},
    data::{
        ApprovalDefaults, ApproverRole, BotCreated, BotMemberEdit, Change, InviteCreated,
        InviteRequest, MachineInfo, Member, MemberKind, MemberLevel, ModelChoice, Ownership,
        RunnerChange, RunnerSetup, TeamRole,
    },
    theme,
    ui::{
        self,
        native::{
            AlertLayout, BadgeState, FormRow, GroupedForm, MenuRow, NativeCheckbox, NativeSwitch,
            NativeTextField, NativeType as _, PushSize, PushStyle, SearchField, SectionTitle,
            SheetLayout, SheetWidth, StatusBadge, alert_button, disabled_push, inline_commit,
            menu_separator, menu_surface, metrics, native_colors, page::outline_badge, push_button,
            tokens,
        },
    },
};

/// Members in list order: me, the other owners, the other people, then bot
/// members, then deactivated members; by name inside each part.
pub fn sorted(mut members: Vec<Member>, me: Option<&str>) -> Vec<Member> {
    let rank = |m: &Member| {
        if m.deactivated {
            4
        } else if m.is_bot() {
            3
        } else if me == Some(m.id.as_str()) {
            0
        } else if m.level == MemberLevel::Owner {
            1
        } else {
            2
        }
    };
    members.sort_by_cached_key(|m| (rank(m), m.name.trim().to_lowercase()));
    members
}

/// 单次花费超过 ¥…: whole yuan, 1 to 1,000,000; empty is no limit.
pub fn parse_spend(text: &str) -> Result<Option<u32>, ()> {
    let t = text
        .trim()
        .trim_start_matches('¥')
        .trim()
        .replace([',', '，'], "");
    if t.is_empty() {
        return Ok(None);
    }
    match t.parse::<u32>() {
        Ok(n) if (1..=1_000_000).contains(&n) => Ok(Some(n)),
        _ => Err(()),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The width of every select in the 成员 tab (2.8: one value column).
const SELECT_WIDTH: gpui::Pixels = tokens::size::SELECT_WIDTH;
/// The spend limit field (2.8 number field).
const SPEND_WIDTH: gpui::Pixels = metrics::LABEL_COLUMN;

/// The spend limit as the field shows it: "1,000,000" (the "¥" is the
/// field's prefix), or empty (不限).
fn spend_text(n: Option<u32>) -> String {
    n.map(|n| widgets::grouped(n.into())).unwrap_or_default()
}

/// What the 成员 pane draws, read from the provider when it changes rather
/// than on every frame: the members come from the store, and each AI
/// member's word reads the asks and the runs (scrolling redraws the pane
/// every frame).
#[derive(Default)]
struct Roster {
    owner: bool,
    /// I am the 所有者: the 「设为…」 items show and I can stop 管理员.
    team_owner: bool,
    /// One person uses the team: no 身份 shows (design-roles 3.10).
    solo: bool,
    /// Each member's 身份 by member id.
    roles: std::collections::HashMap<String, TeamRole>,
    me: Option<String>,
    /// Sorted for the pane (`sorted`).
    members: Vec<Member>,
    /// Member ids whose one-line name collides with another listed member's.
    same_ids: std::collections::HashSet<String>,
    /// Precomputed lowercased search haystack (`name + "\n" + role`) by member id.
    search_lower: std::collections::HashMap<String, String>,
    /// An AI member's word (等你, 在做 n/m, 空闲) by member id.
    words: std::collections::HashMap<String, String>,
}

impl Roster {
    fn rules_only(services: &Services) -> Self {
        Roster {
            owner: i_am_owner(services),
            ..Self::default()
        }
    }

    fn read(services: &Services) -> Self {
        let me = services.me();
        let all = services.provider.members();
        let roles = all
            .iter()
            .map(|m| (m.id.clone(), TeamRole::of(m, &all)))
            .collect();
        // A deleted AI member is gone from the team, also from 已停用.
        let members = sorted(
            all.into_iter().filter(Member::is_listed).collect(),
            me.as_deref(),
        );
        let mut seen = std::collections::HashMap::<String, usize>::new();
        let mut one_lines = Vec::with_capacity(members.len());
        let mut search_lower = std::collections::HashMap::with_capacity(members.len());
        for m in &members {
            let key = one_line(&m.name).to_lowercase();
            *seen.entry(key.clone()).or_default() += 1;
            one_lines.push(key);
            let hay = match m.role.as_deref() {
                Some(r) if !r.is_empty() => {
                    format!("{}\n{}", m.name.to_lowercase(), r.to_lowercase())
                }
                _ => m.name.to_lowercase(),
            };
            search_lower.insert(m.id.clone(), hay);
        }
        let same_ids = members
            .iter()
            .zip(one_lines)
            .filter(|(_, k)| seen.get(k).copied().unwrap_or(0) > 1)
            .map(|(m, _)| m.id.clone())
            .collect();
        let words = Self::words(services, me.as_deref(), &members);
        Roster {
            owner: i_am_owner(services),
            team_owner: super::i_am_team_owner(services),
            solo: super::solo_in(&members),
            roles,
            me,
            members,
            same_ids,
            search_lower,
            words,
        }
    }

    fn words(
        services: &Services,
        me: Option<&str>,
        members: &[Member],
    ) -> std::collections::HashMap<String, String> {
        members
            .iter()
            .filter(|m| m.is_bot() && !m.deactivated)
            .map(|m| {
                let word = crate::views::members_page::ai_member_word(
                    services.provider.as_ref(),
                    me,
                    &m.id,
                );
                (m.id.clone(), word)
            })
            .collect()
    }

    fn same_name(&self, m: &Member) -> bool {
        self.same_ids.contains(&m.id)
    }

    fn matches(&self, m: &Member, query: &str) -> bool {
        query.is_empty()
            || self
                .search_lower
                .get(&m.id)
                .is_some_and(|hay| hay.contains(query))
    }
}

pub struct MembersPage {
    services: Services,
    roster: Roster,
    /// The last row request's result (level or deactivate).
    status: Status,
    rules: Option<ApprovalDefaults>,
    rules_status: Status,
    spend: Entity<InputState>,
    filter: Option<Entity<InputState>>,
    /// What the pane draws: both parts in Settings (self-tests), one in 团队管理.
    part: MembersPart,
    _subscriptions: Vec<Subscription>,
}

/// The parts of the 成员 pane: the roster, and 默认规则.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MembersPart {
    #[default]
    Both,
    Roster,
    Rules,
}

impl MembersPage {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_part(services, MembersPart::Both, window, cx)
    }

    pub fn new_part(
        services: Services,
        part: MembersPart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let spend =
            cx.new(|cx| InputState::new(window, cx).placeholder(s::RULES_SPEND_PLACEHOLDER));
        let mut subscriptions = Vec::new();
        let filter = (part != MembersPart::Rules).then(|| {
            let f = cx.new(|cx| InputState::new(window, cx).placeholder(s::MEMBERS_FILTER));
            subscriptions.push(cx.subscribe(&f, |_, _, e: &InputEvent, cx| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            }));
            f
        });
        subscriptions.push(
            cx.subscribe(&services.hub, |this, _, changes: &Changes, cx| {
                if changes.any(|c| matches!(c, Change::Members | Change::Session)) {
                    this.roster = if this.part == MembersPart::Rules {
                        Roster::rules_only(&this.services)
                    } else {
                        Roster::read(&this.services)
                    };
                    cx.notify();
                } else if this.part != MembersPart::Rules
                    && changes.any(|c| {
                        matches!(
                            c,
                            Change::Todo | Change::Runs { .. } | Change::Messages { .. }
                        )
                    })
                {
                    // An AI member's word follows its asks and runs.
                    let words = Roster::words(
                        &this.services,
                        this.roster.me.as_deref(),
                        &this.roster.members,
                    );
                    if words != this.roster.words {
                        this.roster.words = words;
                        cx.notify();
                    }
                }
            }),
        );
        subscriptions.push(inline_commit(
            &spend,
            window,
            cx,
            |this, text, window, cx| this.commit_spend(&text, window, cx),
        ));
        let roster = if part == MembersPart::Rules {
            Roster::rules_only(&services)
        } else {
            Roster::read(&services)
        };
        Self {
            roster,
            services,
            status: Status::Idle,
            rules: None,
            rules_status: Status::Idle,
            spend,
            filter,
            part,
            _subscriptions: subscriptions,
        }
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn rules(&self) -> Option<&ApprovalDefaults> {
        self.rules.as_ref()
    }

    /// 所有者: gives a member a 身份 (「设为…」).
    pub fn set_role(&mut self, id: String, role: TeamRole, cx: &mut Context<Self>) {
        let reply = self.services.provider.set_member_role(&id, role);
        self.status = Status::Idle;
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(_) => Status::Idle,
                    Err(e) => Status::Failed(super::role_error_text(e).into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_deactivated(&mut self, id: String, off: bool, cx: &mut Context<Self>) {
        let reply = self.services.provider.set_member_deactivated(&id, off);
        let reactivated = !off;
        self.status = Status::Idle;
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(_) if reactivated => Status::Done(s::REACTIVATE_HINT.into()),
                    Ok(_) => Status::Idle,
                    Err(e) => Status::from_error(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Owner: picks an image file and uploads it as an AI member's avatar.
    fn choose_avatar(&mut self, id: String, cx: &mut Context<Self>) {
        if self.status.busy() {
            return;
        }
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let provider = self.services.provider.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let Ok(reply) = this.update(cx, |this, cx| {
                this.status = Status::Busy(s::AVATAR_UPLOADING.into());
                cx.notify();
                provider.upload_member_avatar(&id, path)
            }) else {
                return;
            };
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(_) => Status::Done(s::AVATAR_DONE.into()),
                    Err(e) => Status::from_error(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_avatar(&mut self, id: String, cx: &mut Context<Self>) {
        let reply = self.services.provider.remove_member_avatar(&id);
        self.run(reply, cx);
    }

    fn run(&mut self, reply: crate::data::AdminReply<Member>, cx: &mut Context<Self>) {
        self.status = Status::Idle;
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(_) => Status::Idle,
                    Err(e) => Status::from_error(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Loads 默认规则.
    /// 团队管理 shows the roster and 默认规则 as two pages.
    pub fn set_part(&mut self, part: MembersPart, cx: &mut Context<Self>) {
        let was_rules = self.part == MembersPart::Rules;
        self.part = part;
        if was_rules && part != MembersPart::Rules {
            self.roster = Roster::read(&self.services);
        }
        cx.notify();
    }

    pub fn refresh_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rules_status.busy() {
            return;
        }
        self.rules_status = Status::Busy(s::LOADING.into());
        let reply = self.services.provider.approval_defaults();
        cx.spawn_in(window, async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(rules) => {
                        let text = spend_text(rules.max_spend_cny);
                        this.spend
                            .update(cx, |st, cx| st.set_value(text, window, cx));
                        this.rules = Some(rules);
                        this.rules_status = Status::Idle;
                    }
                    Err(e) => this.rules_status = Status::from_error(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Saves 默认规则 at once; the server's answer wins, a failure puts the
    /// old rules back.
    pub fn change_rules(&mut self, f: impl FnOnce(&mut ApprovalDefaults), cx: &mut Context<Self>) {
        let Some(before) = self.rules else { return };
        let mut next = before;
        f(&mut next);
        if next == before {
            return;
        }
        self.rules = Some(next);
        self.rules_status = Status::Idle;
        cx.notify();
        let reply = self.services.provider.set_approval_defaults(next);
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(r) => this.rules = Some(r),
                    Err(e) => {
                        this.rules = Some(before);
                        this.rules_status = Status::from_error(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn commit_spend(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rules) = self.rules else { return };
        match parse_spend(text) {
            Ok(n) => {
                // The field shows the value with its separators again.
                let shown = spend_text(n);
                if shown != text.trim() {
                    self.spend
                        .update(cx, |st, cx| st.set_value(shown, window, cx));
                }
                if n != rules.max_spend_cny {
                    self.change_rules(|r| r.max_spend_cny = n, cx);
                }
            }
            Err(()) => {
                self.rules_status = Status::Failed(s::SPEND_INVALID.into());
                let back = spend_text(rules.max_spend_cny);
                self.spend
                    .update(cx, |st, cx| st.set_value(back, window, cx));
                cx.notify();
            }
        }
    }

    fn confirm_deactivate(this: Entity<Self>, member: &Member, window: &mut Window, cx: &mut App) {
        let id = member.id.clone();
        let name = member.name.clone();
        widgets::open_alert(window, cx, move |_, cx| {
            let (page, id) = (this.clone(), id.clone());
            AlertLayout::new(fill(s::DEACTIVATE_TITLE, &[("name", &name)]))
                .icon(widgets::app_icon(cx))
                .message(fill(s::DEACTIVATE_BODY, &[("name", &name)]))
                .buttons([
                    alert_button("deactivate-ok", s::DEACTIVATE, PushStyle::Outline, true, cx)
                        .on_click(move |_, window, cx| {
                            let id = id.clone();
                            page.update(cx, |p, cx| p.set_deactivated(id, true, cx));
                            window.close_dialog(cx);
                        }),
                    alert_button(
                        "deactivate-cancel",
                        common::CANCEL,
                        PushStyle::Outline,
                        false,
                        cx,
                    )
                    .on_click(|_, window, cx| window.close_dialog(cx)),
                ])
                .into_any_element()
        });
    }

    /// One member (2.19, h64): avatar 32, the name (with "你"), 岗位 ·
    /// state (and the kind when another member has the same name), the 级别
    /// select in the value column and "⋯". A deactivated member shows the
    /// 已停用 badge instead of the select.
    fn row(
        &self,
        m: &Member,
        me: Option<&str>,
        owner: bool,
        same_name: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let k = native_colors(cx);
        let is_me = me == Some(m.id.as_str());
        let id = m.id.clone();
        let page = cx.entity();
        // An AI member says the word of its 成员 row (§2.12, review 5 K-19:
        // 等你, 在做 n/m, 空闲); a person says 在线 or 离线.
        let state: Option<String> = if m.deactivated {
            None
        } else if m.is_bot() {
            Some(self.roster.words.get(&m.id).cloned().unwrap_or_default())
        } else if m.online {
            Some(s::MEMBER_ONLINE.to_string())
        } else {
            Some(s::MEMBER_OFFLINE.to_string())
        };
        let role = m
            .role
            .as_deref()
            .map(one_line)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| s::NO_ROLE.to_string());
        // Two members with one name: the kind tells them apart. The 岗位
        // goes last, so it is what truncates first (2.21).
        let kind = same_name.then_some(if m.is_bot() {
            s::KIND_AI
        } else {
            s::KIND_HUMAN
        });
        // Usable: whose AI member it is (design-personal-ai 3.5), first, quietly.
        let whose = whose_bot(m, me, self.roster.solo, |id| {
            self.services
                .provider
                .member(id)
                .map(|p| crate::ui::avatar::name_beside_avatar(&p.name).to_string())
        });
        let detail = whose
            .as_deref()
            .into_iter()
            .chain(kind)
            .chain(state.as_deref())
            .chain(std::iter::once(role.as_str()))
            .collect::<Vec<_>>()
            .join(" · ");
        // 身份 (design-roles 3.9): a word down the column for everyone; a 所有者 changes it from
        // the "⋯" menu. One person alone sees no 身份 at all.
        let role = self
            .roster
            .roles
            .get(&m.id)
            .copied()
            .unwrap_or(TeamRole::Member);
        let value: Option<gpui::AnyElement> = if m.deactivated {
            Some(
                StatusBadge::new(BadgeState::Deactivated, common::MEMBER_DEACTIVATED)
                    .on_group()
                    .into_any_element(),
            )
        } else if self.roster.solo {
            None
        } else {
            Some(outline_badge(super::role_text(role), cx))
        };
        let row = widgets::ItemRow::new(
            ElementId::Name(format!("member-{id}").into()),
            // Beside the avatar a leading emoji is left out (X-01).
            one_line(crate::ui::avatar::name_beside_avatar(&m.name)),
        )
        .media(
            ui::MemberAvatar::new(Some(m), tokens::avatar::MD)
                .status(CharacterStatus::Idle)
                .on(k.group),
        )
        .when(is_me, |r| r.title_lead(outline_badge(s::MEMBER_ME, cx)))
        .description(detail)
        .when_some(value, |r, v| r.value(v))
        .muted(m.deactivated);
        if !owner {
            // My own AI member is mine to edit (design-personal-ai 3.1).
            if me.is_some_and(|me| m.is_bot() && m.owner_id.as_deref() == Some(me)) {
                return row
                    .menu(self.own_bot_menu(m, window, cx))
                    .into_any_element();
            }
            // Keep the "⋯" column when my own AI member's row has one, so the badges line up.
            let any_own = me.is_some_and(|me| {
                self.roster
                    .members
                    .iter()
                    .any(|x| x.is_bot() && x.owner_id.as_deref() == Some(me))
            });
            if any_own {
                return row.menu(div().size(tokens::height::SM)).into_any_element();
            }
            return row.into_any_element();
        }
        let team_owner = self.roster.team_owner;
        let offer = super::roles_to_offer(m, role, me, team_owner);
        let may_stop = super::may_deactivate(role, team_owner);
        if is_me || !super::has_member_menu(m, &offer, may_stop) {
            // Keep the "⋯" column so the badges line up.
            return row.menu(div().size(tokens::height::SM)).into_any_element();
        }
        // "⋯": 编辑… and 更换形象… for an AI member, 「设为…」 for the 所有者, 停用…; or 恢复.
        let member = m.clone();
        let deactivated = m.deactivated;
        let more = widgets::more_button(
            ElementId::Name(format!("member-more-{id}").into()),
            window,
            cx,
        )
        .dropdown_menu(move |menu, _, _| {
            let page = page.clone();
            if deactivated {
                if !may_stop {
                    return menu;
                }
                let target = member.id.clone();
                return menu.item(PopupMenuItem::new(s::REACTIVATE).on_click(move |_, _, cx| {
                    let target = target.clone();
                    page.update(cx, |p, cx| p.set_deactivated(target, false, cx));
                }));
            }
            let menu = if member.is_bot() {
                let (edit_page, edit_member) = (page.clone(), member.clone());
                let (page, member) = (page.clone(), member.clone());
                let menu = menu.item(PopupMenuItem::new(s::EDIT).on_click(move |_, window, cx| {
                    let services = edit_page.read(cx).services.clone();
                    open_edit_bot(services, &edit_member, window, cx);
                }));
                let (avatar_page, avatar_id) = (page.clone(), member.id.clone());
                let menu = menu.item(PopupMenuItem::new(s::AVATAR_CHOOSE).on_click(
                    move |_, _, cx| {
                        let id = avatar_id.clone();
                        avatar_page.update(cx, |p, cx| p.choose_avatar(id, cx));
                    },
                ));
                // A photo wins over the character, so it can be taken off again.
                let menu = if member.avatar_url.is_some() {
                    let (remove_page, remove_id) = (page.clone(), member.id.clone());
                    menu.item(
                        PopupMenuItem::new(s::REMOVE_AVATAR).on_click(move |_, _, cx| {
                            let id = remove_id.clone();
                            remove_page.update(cx, |p, cx| p.remove_avatar(id, cx));
                        }),
                    )
                } else {
                    menu
                };
                // No look to change without the character pack.
                if characters::available() {
                    menu.item(PopupMenuItem::new(s::CHANGE_CHARACTER).on_click(
                        move |_, window, cx| {
                            let services = page.read(cx).services.clone();
                            open_character(services, &member, window, cx);
                        },
                    ))
                } else {
                    menu
                }
            } else {
                menu
            };
            let menu = if offer.is_empty() {
                menu
            } else {
                let menu = if member.is_bot() {
                    menu.separator()
                } else {
                    menu
                };
                offer.iter().fold(menu, |menu, &role| {
                    let (page, target, name) =
                        (page.clone(), member.id.clone(), member.name.clone());
                    menu.item(PopupMenuItem::new(super::set_role_text(role)).on_click(
                        move |_, window, cx| {
                            let (page, target) = (page.clone(), target.clone());
                            super::ask_before_role(
                                role,
                                &name,
                                move |_, cx| {
                                    let target = target.clone();
                                    page.update(cx, |p, cx| p.set_role(target, role, cx));
                                },
                                window,
                                cx,
                            );
                        },
                    ))
                })
            };
            if !may_stop {
                return menu;
            }
            let lead = member.is_bot() || !offer.is_empty();
            let member = member.clone();
            let menu = if lead { menu.separator() } else { menu };
            menu.item(
                PopupMenuItem::new(s::DEACTIVATE_MENU).on_click(move |_, window, cx| {
                    Self::confirm_deactivate(page.clone(), &member, window, cx)
                }),
            )
        });
        row.menu(more).into_any_element()
    }

    /// "⋯" of my own AI member when I am not an admin: 编辑…, 更换形象, 停用… (or 恢复 while I
    /// have no other one).
    fn own_bot_menu(
        &self,
        m: &Member,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let page = cx.entity();
        let member = m.clone();
        let may_restore = self
            .roster
            .me
            .as_deref()
            .is_some_and(|me| crate::data::may_add_own_bot(&self.roster.members, me));
        widgets::more_button(
            ElementId::Name(format!("member-more-{}", m.id).into()),
            window,
            cx,
        )
        .dropdown_menu(move |menu, _, _| {
            let page = page.clone();
            if member.deactivated {
                if !may_restore {
                    return menu;
                }
                let target = member.id.clone();
                return menu.item(PopupMenuItem::new(s::REACTIVATE).on_click(move |_, _, cx| {
                    let target = target.clone();
                    page.update(cx, |p, cx| p.set_deactivated(target, false, cx));
                }));
            }
            let (edit_page, edit_member) = (page.clone(), member.clone());
            let menu = menu.item(PopupMenuItem::new(s::EDIT).on_click(move |_, window, cx| {
                let services = edit_page.read(cx).services.clone();
                open_edit_bot(services, &edit_member, window, cx);
            }));
            let menu = if characters::available() {
                let (look_page, look_member) = (page.clone(), member.clone());
                menu.item(
                    PopupMenuItem::new(s::CHANGE_CHARACTER).on_click(move |_, window, cx| {
                        let services = look_page.read(cx).services.clone();
                        open_character(services, &look_member, window, cx);
                    }),
                )
            } else {
                menu
            };
            let member = member.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new(s::DEACTIVATE_MENU).on_click(move |_, window, cx| {
                        Self::confirm_deactivate(page.clone(), &member, window, cx)
                    }),
                )
        })
        .into_any_element()
    }

    /// 默认规则 (2.19): switches, the spend limit as a number field with
    /// "¥" in it and separators, and who approves; its loading and failed
    /// states.
    fn rules_section(&self, owner: bool, window: &Window, cx: &mut Context<Self>) -> gpui::Div {
        // Usable (design-github-identity.zh.md §3.5): the gated actions follow the
        // computer, not the approver select; said once above the rows.
        let about = format!(
            "{}\n{}",
            if owner {
                s::RULES_FOOTER
            } else {
                s::RULES_READONLY
            },
            s::RULES_GATED_NOTE
        );
        // 团队管理 › 默认规则 has the page title above it: the section title
        // would say 默认规则 a second time, so only the description stays.
        let header: gpui::AnyElement = if self.part == MembersPart::Rules {
            div()
                .max_w(tokens::layout::PAGE_MEASURE)
                .n_body()
                .text_color(native_colors(cx).secondary)
                .child(about)
                .into_any_element()
        } else {
            SectionTitle::new(s::RULES)
                .description(about)
                .into_any_element()
        };
        let section = |header: gpui::AnyElement, body: gpui::AnyElement| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(metrics::GROUP_HEADER_GAP)
                .child(header)
                .child(body)
        };
        let Some(r) = self.rules else {
            let body = match &self.rules_status {
                Status::Failed(t) => widgets::failed_alert(
                    "rules-failed",
                    s::RULES_FAILED,
                    Some(t.clone()),
                    Some(widgets::retry_button("rules-retry", cx).on_click(
                        cx.listener(|this, _, window, cx| this.refresh_rules(window, cx)),
                    )),
                    cx,
                ),
                _ => GroupedForm::new()
                    .row(widgets::list_loading("rules-loading", 2, false, cx))
                    .into_any_element(),
            };
            return section(header, body);
        };
        let page = cx.entity();
        let switch = |id: &'static str,
                      label: &'static str,
                      on: bool,
                      set: fn(&mut ApprovalDefaults, bool)| {
            let page = page.clone();
            FormRow::new(label).control(
                NativeSwitch::new(id, on)
                    .name(label)
                    .disabled(!owner)
                    .on_change(move |v, _, cx| {
                        page.update(cx, |p, cx| p.change_rules(|r| set(r, v), cx))
                    }),
            )
        };
        let spend_bad =
            matches!(&self.rules_status, Status::Failed(t) if t.as_ref() == s::SPEND_INVALID);
        // 2.8 number field: "¥" at x + 12, the amount right-aligned in
        // tabular figures (review 3 C1-08). No prefix on the empty 不限.
        let has_spend = !self.spend.read(cx).value().trim().is_empty();
        let spend = NativeTextField::new("rules-spend", &self.spend)
            .width(SPEND_WIDTH)
            .align(gpui::TextAlign::Right)
            .when(has_spend, |f| {
                f.leading(
                    div()
                        .flex_none()
                        .n_body()
                        .text_color(native_colors(cx).secondary)
                        .child(s::RULES_SPEND_PREFIX),
                )
            })
            .disabled(!owner)
            .error(spend_bad);
        let approver_text = |a: ApproverRole| match a {
            ApproverRole::Requester => s::APPROVER_REQUESTER,
            ApproverRole::Owners => s::APPROVER_OWNERS,
        };
        let current = r.approver;
        let approver_page = page.clone();
        let approver = disabled_push(
            widgets::popup_fixed(
                "rules-approver",
                approver_text(current),
                SELECT_WIDTH,
                window,
                cx,
            ),
            !owner,
            cx,
        )
        .dropdown_menu(move |menu, _, _| {
            [ApproverRole::Requester, ApproverRole::Owners]
                .into_iter()
                .fold(menu, |menu, a| {
                    let page = approver_page.clone();
                    menu.item(
                        PopupMenuItem::new(approver_text(a))
                            .checked(a == current)
                            .on_click(move |_, _, cx| {
                                page.update(cx, |p, cx| p.change_rules(|r| r.approver = a, cx))
                            }),
                    )
                })
        });
        let group = GroupedForm::new()
            .row(switch(
                "rules-merge",
                s::RULES_MERGE,
                r.merge_main,
                |r, v| r.merge_main = v,
            ))
            .row(switch(
                "rules-deploy",
                s::RULES_DEPLOY,
                r.deploy_prod,
                |r, v| r.deploy_prod = v,
            ))
            // At rest the amount is right-aligned (2.8 number field).
            .row(
                FormRow::new(s::RULES_SPEND)
                    .when(owner, |row| row.detail(s::RULES_SPEND_HINT))
                    .control(spend),
            )
            .row(FormRow::new(s::RULES_APPROVER).control(approver));
        // A value the server refused or a spend that is not a number: the
        // Alert under the group.
        let failed = match &self.rules_status {
            Status::Failed(t) => Some(widgets::failed_alert(
                "rules-save-failed",
                s::RULES_SAVE_FAILED,
                Some(t.clone()),
                None,
                cx,
            )),
            _ => None,
        };
        section(
            header,
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(tokens::space::S12)
                .child(group)
                .children(failed)
                .into_any_element(),
        )
    }
}

impl Render for MembersPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = self.roster.owner;
        if self.part == MembersPart::Rules {
            // The admin body already spaces its pages from the header: only the
            // hairline stays, so a first card's ring is not clipped.
            return widgets::pane()
                .pt(metrics::HAIRLINE)
                .child(self.rules_section(owner, window, cx));
        }
        if self.filter.is_none() {
            let f = cx.new(|cx| InputState::new(window, cx).placeholder(s::MEMBERS_FILTER));
            self._subscriptions
                .push(cx.subscribe(&f, |_, _, e: &InputEvent, cx| {
                    if matches!(e, InputEvent::Change) {
                        cx.notify();
                    }
                }));
            self.filter = Some(f);
            if self.roster.members.is_empty() {
                self.roster = Roster::read(&self.services);
            }
        }
        let me = self.roster.me.clone();
        let members = &self.roster.members;
        let same_name = |m: &Member| self.roster.same_name(m);
        let query = self
            .filter
            .as_ref()
            .map(|f| f.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let matches = |m: &Member| self.roster.matches(m, &query);
        let (active, off): (Vec<&Member>, Vec<&Member>) =
            members.iter().partition(|m| !m.deactivated);
        let active_rows: Vec<gpui::AnyElement> = active
            .iter()
            .filter(|m| matches(m))
            .map(|m| self.row(m, me.as_deref(), owner, same_name(m), window, cx))
            .collect();
        let services = self.services.clone();
        let bot_services = self.services.clone();
        let mut header = SectionTitle::new(s::PAGE_MEMBERS)
            .count(active.len() as u32)
            .description(if owner {
                s::MEMBERS_NOTE
            } else {
                s::MEMBERS_READONLY
            });
        if owner {
            header = header.action(
                div()
                    .flex()
                    .gap(tokens::space::S8)
                    .child(
                        push_button(
                            "member-add-ai",
                            s::ADD_AI_OPEN,
                            PushStyle::Outline,
                            PushSize::Small,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            open_add_bot(bot_services.clone(), window, cx);
                        }),
                    )
                    .child(
                        push_button(
                            "member-invite",
                            s::INVITE_OPEN,
                            PushStyle::Default,
                            PushSize::Small,
                            cx,
                        )
                        .on_click(move |_, window, cx| {
                            open_invite(services.clone(), window, cx);
                        }),
                    ),
            );
        } else if let Some(me) = me.as_deref() {
            // A member adds one AI member of his own (design-personal-ai 3.5).
            let may = crate::data::may_add_own_bot(members, me);
            let add = disabled_push(
                push_button(
                    "member-add-ai",
                    s::ADD_AI_OPEN,
                    PushStyle::Outline,
                    PushSize::Small,
                    cx,
                ),
                !may,
                cx,
            )
            .when(!may, |b| b.tooltip(s::ADD_AI_OWN_LIMIT))
            .on_click(move |_, window, cx| {
                open_add_bot(bot_services.clone(), window, cx);
            });
            header = header.action(add);
            if !may {
                header = header.description(s::ADD_AI_OWN_LIMIT);
            }
        }
        let list = if active_rows.is_empty() {
            widgets::list_empty(ui::Sym::Search, s::MEMBERS_NO_MATCH, None, cx).into_any_element()
        } else {
            widgets::item_rows(active_rows, tokens::avatar::MD, cx).into_any_element()
        };
        let status = match &self.status {
            Status::Failed(t) => Some(widgets::failed_alert(
                "members-failed",
                s::MEMBERS_FAILED,
                Some(t.clone()),
                None,
                cx,
            )),
            Status::Done(t) => Some(widgets::quiet(t.clone(), cx).into_any_element()),
            _ => None,
        };
        let column = tokens::size::SETTINGS_COLUMN - metrics::GROUP_MARGIN * 2.;
        let members_section = widgets::section(
            header,
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(tokens::space::S12)
                .children(
                    self.filter
                        .as_ref()
                        .map(|f| SearchField::new("members-filter", f).width(column)),
                )
                .child(GroupedForm::new().row(list))
                .children(status),
        );
        let off_rows: Vec<gpui::AnyElement> = off
            .iter()
            .filter(|m| matches(m))
            .map(|m| self.row(m, me.as_deref(), owner, same_name(m), window, cx))
            .collect();
        let off_section = (!off_rows.is_empty()).then(|| {
            widgets::section(
                SectionTitle::new(s::MEMBERS_DEACTIVATED)
                    .count(off_rows.len() as u32)
                    .description(s::MEMBERS_DEACTIVATED_HINT),
                GroupedForm::new().row(widgets::item_rows(off_rows, tokens::avatar::MD, cx)),
            )
        });
        widgets::pane()
            .child(members_section)
            .children(off_section)
            .when(self.part == MembersPart::Both, |p| {
                p.child(self.rules_section(owner, window, cx))
            })
    }
}

/// A one-time secret (§7.1 sheet body): its label, then the value in a
/// standalone-field box with a copy button. The value is never logged.
fn secret_row(id: &'static str, label: &'static str, value: &str, cx: &App) -> gpui::Div {
    let k = native_colors(cx);
    let value: SharedString = value.to_string().into();
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(crate::ui::native::tokens::space::S4)
        .child(div().n_body().text_color(k.label).child(label))
        .child(
            div()
                .w_full()
                .min_h(metrics::FIELD)
                .pl(metrics::FIELD_PAD)
                .pr(px(2.))
                .py(px(3.))
                .rounded(metrics::FIELD_RADIUS)
                .bg(k.content)
                .border_1()
                .border_color(k.separator)
                .flex()
                .items_start()
                .gap(crate::ui::native::tokens::space::S6)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .font_family(theme::mono_font_family())
                        .text_size(crate::ui::native::tokens::text::META.0)
                        .line_height(px(18.))
                        .text_color(k.label)
                        .child(value.clone()),
                )
                .child(Clipboard::new(id).tooltip(s::COPY).value(value)),
        )
}

/// A row of a sheet form (2.8) with a full-width field; `invalid` turns
/// the field and its label destructive.
fn field_row(
    label: &'static str,
    id: &'static str,
    state: &Entity<InputState>,
    invalid: bool,
    cx: &App,
) -> gpui::Div {
    sheet_form_row(
        label,
        NativeTextField::new(id, state).full_width().error(invalid),
        cx,
    )
}

/// The field problems of a name and 岗位: whether the default button is
/// off, then the name's and the 岗位's message. An empty name only turns
/// the button off.
fn name_role_problem(name: &str, role: &str) -> (bool, Option<String>, Option<String>) {
    let name_err = (!name.is_empty())
        .then(|| widgets::check_len(name, 64).err())
        .flatten();
    let role_err = widgets::check_len(role, 64).err();
    (
        name.is_empty() || name_err.is_some() || role_err.is_some(),
        name_err,
        role_err,
    )
}

/// A server refusal in a sheet (2.15): an Alert in the sheet with 重试,
/// never a second modal over it.
fn refusal(
    id: &'static str,
    status: &Status,
    title: &'static str,
    retry: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> Option<gpui::AnyElement> {
    match status {
        Status::Failed(t) => Some(widgets::failed_alert(
            id,
            title,
            Some(t.clone()),
            Some(
                widgets::retry_button(SharedString::from(format!("{id}-retry")), cx)
                    .on_click(move |_, window, cx| retry(window, cx)),
            ),
            cx,
        )),
        _ => None,
    }
}

/// The two large buttons at the bottom of a form sheet: 取消 and `default`.
fn sheet_actions(
    id: &'static str,
    default: &'static str,
    busy: bool,
    submit: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> [Button; 2] {
    [
        push_button(
            SharedString::from(format!("{id}-cancel")),
            common::CANCEL,
            PushStyle::Outline,
            PushSize::Regular,
            cx,
        )
        .on_click(|_, window, cx| window.close_dialog(cx)),
        disabled_push(
            push_button(
                SharedString::from(format!("{id}-submit")),
                default,
                PushStyle::Default,
                PushSize::Regular,
                cx,
            ),
            busy,
            cx,
        )
        .on_click(move |_, window, cx| submit(window, cx)),
    ]
}

/// The 完成 button of a sheet that only shows a result.
fn done_button(id: &'static str, cx: &App) -> Button {
    push_button(id, s::DONE, PushStyle::Default, PushSize::Regular, cx)
        .on_click(|_, window, cx| window.close_dialog(cx))
}
/// Columns of the look grid: 26 looks and one random cell make 3 rows of
/// 9 (2.9 avatar grid).
const PICKER_COLUMNS: f32 = 9.;

/// The tint of the picker's tiles for a member called `name` who wears
/// `selected`: the key a member's avatar tile uses (the roster name, else
/// the character), so the grid sits on the tint the avatar has.
pub fn picker_tint(name: &str, selected: Option<CharacterId>, cx: &App) -> gpui::Hsla {
    let named = theme::MEMBER_TINTS
        .iter()
        .any(|n| n.eq_ignore_ascii_case(name.trim()));
    let k = theme::colors(cx);
    match selected {
        Some(c) if !named => k.member_tint(c.as_str()),
        _ => k.member_tint(name),
    }
}

/// The 26 characters and a random cell as a 9-column grid of 40 ghost
/// buttons, gap 8, each character in its squircle tile on `tint` (§1.6:
/// dark art disappears on a dark fill, light art on a light one); the
/// chosen one has the selected fill and a `label` edge around its tile.
/// `pick` gets the clicked (or the random) character.
///
/// The grid is one Tab stop (§2.9 grid, E3): the focused tile, else the
/// chosen one, else the first; ← → ↑ ↓ walk the tiles inside it.
pub fn character_picker(
    id: &'static str,
    selected: Option<CharacterId>,
    tint: gpui::Hsla,
    disabled: bool,
    pick: impl Fn(CharacterId, &mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    let count = CharacterId::ALL.len() + 1;
    // The tile inside its 40 button: 2 on each side for the selected edge.
    let tile = cell_tile();
    let edge = theme::colors(cx).tile_edge();
    let scale = window.scale_factor();
    let handles = window
        .use_keyed_state(
            SharedString::from(format!("{id}-focus")),
            cx,
            move |_, cx| (0..count).map(|_| cx.focus_handle()).collect::<Vec<_>>(),
        )
        .read(cx)
        .clone();
    let focused = handles.iter().position(|h| h.is_focused(window));
    let rover = focused
        .or_else(|| selected.and_then(|c| CharacterId::ALL.iter().position(|x| *x == c)))
        .unwrap_or(0);
    let k = native_colors(cx);
    let cell = tokens::avatar::LG;
    let gap = tokens::space::S8;
    let random_pick = pick.clone();
    let last = count - 1;
    let random =
        crate::ui::native::tile_button(SharedString::from(format!("{id}-random")), cell, false, cx)
            .track_focus(&handles[last])
            .tab_stop(rover == last)
            .disabled(disabled)
            .tooltip(s::CHARACTER_RANDOM)
            // A cell of the grid like its siblings: the same squircle, on
            // a quiet fill that shows on a sheet and on a group, with the
            // dice (not the page's reload arrow).
            .child(
                div()
                    .size(tile)
                    .rounded(theme::radius::bot(tile))
                    .bg(k.on_group)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(crate::ui::icons::icon(
                        ui::Sym::Random,
                        tokens::icon::MD,
                        k.secondary,
                    )),
            )
            .on_click(move |_, window, cx| {
                let all = CharacterId::ALL;
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_nanos() as usize)
                    .unwrap_or(0);
                let mut c = all[nanos % all.len()];
                if Some(c) == selected {
                    c = all[(nanos + 1) % all.len()];
                }
                random_pick(c, window, cx)
            });
    // ← → ↑ ↓ walk the tiles (§2.9 grid, review 3 C1-10): a key on a
    // focused tile bubbles here and moves the focus, ↑ / ↓ by a row; the
    // walk stops at the grid's edges.
    let walk_handles = handles.clone();
    let walk = move |e: &gpui::KeyDownEvent, window: &mut Window, cx: &mut App| {
        if e.keystroke.modifiers.modified() {
            return;
        }
        let Some(at) = walk_handles.iter().position(|h| h.is_focused(window)) else {
            return;
        };
        let columns = PICKER_COLUMNS as usize;
        let to = match e.keystroke.key.as_str() {
            "right" => (at + 1 < count).then_some(at + 1),
            "left" => at.checked_sub(1),
            "down" => (at + columns < count).then_some(at + columns),
            "up" => at.checked_sub(columns),
            _ => return,
        };
        if let Some(to) = to {
            window.focus(&walk_handles[to], cx);
        }
        cx.stop_propagation();
    };
    // Centered in its column, so the void is shared by both sides.
    let grid = div()
        .w(cell * PICKER_COLUMNS + gap * (PICKER_COLUMNS - 1.))
        .flex()
        .flex_wrap()
        .gap(gap)
        .children(CharacterId::ALL.iter().enumerate().map(|(ix, c)| {
            let c = *c;
            let pick = pick.clone();
            crate::ui::native::tile_button(
                ElementId::NamedInteger(id.into(), ix as u64),
                cell,
                selected == Some(c),
                cx,
            )
            .track_focus(&handles[ix])
            .tab_stop(rover == ix)
            .disabled(disabled)
            .child(
                div()
                    .size(tile)
                    .rounded(theme::radius::bot(tile))
                    .bg(tint)
                    .shadow(edge.clone())
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(characters::tile::tile_image(
                        c,
                        CharacterStatus::Idle.into(),
                        tile,
                        scale,
                    )),
            )
            .on_click(move |_, window, cx| pick(c, window, cx))
        }))
        .child(random);
    div()
        .w_full()
        .flex()
        .justify_center()
        .on_key_down(walk)
        .child(grid)
}

/// The tile of one picker cell: the 40 cell less 2 on each side.
fn cell_tile() -> gpui::Pixels {
    tokens::avatar::LG - tokens::space::S4
}

/// The look a new bot gets until one is picked by hand: the roster's character for `name`,
/// else the first of the 26 that no member in `taken` uses, else the first one.
pub fn default_character(name: &str, taken: &[CharacterId]) -> CharacterId {
    characters::roster_character(name)
        .or_else(|| {
            CharacterId::ALL
                .iter()
                .copied()
                .find(|c| !taken.contains(c))
        })
        .unwrap_or(CharacterId::ALL[0])
}

// --- invite ---

/// The 邀请成员 sheet: a form, then the code shown once.
pub struct InviteForm {
    services: Services,
    name: Entity<InputState>,
    role: Entity<InputState>,
    status: Status,
    created: Option<InviteCreated>,
    done: widgets::DoneStep,
    _subscriptions: Vec<Subscription>,
}

impl InviteForm {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(s::INVITE_NAME_PLACEHOLDER));
        let role = cx.new(|cx| InputState::new(window, cx).placeholder(s::ROLE_PLACEHOLDER));
        // The default button and the field errors follow the typing.
        let notify =
            |_: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            };
        let subscriptions = vec![cx.subscribe(&name, notify), cx.subscribe(&role, notify)];
        Self {
            services,
            name,
            role,
            status: Status::Idle,
            created: None,
            done: widgets::DoneStep::new(cx),
            _subscriptions: subscriptions,
        }
    }

    pub fn created(&self) -> Option<&InviteCreated> {
        self.created.as_ref()
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn fill(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.name
            .update(cx, |st, cx| st.set_value(name.to_string(), window, cx));
    }

    /// Types `role` into 岗位 (self-test scenes).
    pub fn fill_role(&mut self, role: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.role
            .update(cx, |st, cx| st.set_value(role.to_string(), window, cx));
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.status.busy() || self.created.is_some() {
            return;
        }
        let name = self.name.read(cx).value().trim().to_string();
        let role = self.role.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.status = Status::Failed(s::NAME_REQUIRED.into());
            cx.notify();
            return;
        }
        if let Err(e) = widgets::check_len(&name, 64).and(widgets::check_len(&role, 64)) {
            self.status = Status::Failed(e.into());
            cx.notify();
            return;
        }
        let reply = self.services.provider.create_invite(InviteRequest {
            name,
            // An invite is for a person: 添加 AI 成员 is the one way to add an AI member.
            kind: MemberKind::Human,
            // design-roles 3.9: everyone joins as 普通成员; a 所有者 gives 身份 afterwards.
            level: MemberLevel::Member,
            role: (!role.is_empty()).then_some(role),
        });
        self.status = Status::Busy(s::SAVING.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(created) => {
                        this.created = Some(created);
                        this.status = Status::Idle;
                    }
                    Err(e) => this.status = Status::from_error(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for InviteForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(created) = &self.created {
            let layout = SheetLayout::new(s::INVITE_CREATED)
                .explanation(s::SHOWN_ONCE)
                .body(secret_row(
                    "invite-code",
                    s::INVITE_CODE,
                    created.code.expose(),
                    cx,
                ))
                .body(widgets::quiet(
                    fill(
                        s::INVITE_EXPIRES,
                        &[("date", &widgets::date_text(created.expires_at))],
                    ),
                    cx,
                ))
                .body(secret_row(
                    "invite-download",
                    s::INVITE_DOWNLOAD,
                    created.download_url.expose(),
                    cx,
                ))
                .body(widgets::quiet(s::INVITE_DOWNLOAD_HINT, cx))
                .buttons([done_button("invite-done", cx)]);
            return self.done.show(layout, window, cx);
        }
        let busy = self.status.busy();
        let (off, name_err, role_err) = name_role_problem(
            self.name.read(cx).value().trim(),
            self.role.read(cx).value().trim(),
        );
        let (submit, retry) = (cx.entity(), cx.entity());
        let failed = refusal(
            "invite-failed",
            &self.status,
            s::INVITE_FAILED,
            move |_, cx| retry.update(cx, |f, cx| f.submit(cx)),
            cx,
        );
        SheetLayout::new(s::INVITE)
            .explanation(s::INVITE_HINT)
            .body(
                sheet_form()
                    .child(field_row(
                        s::NAME,
                        "member-name",
                        &self.name,
                        name_err.is_some(),
                        cx,
                    ))
                    .child(field_row(
                        s::ROLE,
                        "member-role",
                        &self.role,
                        role_err.is_some(),
                        cx,
                    )),
            )
            .when_some(failed, |l, f| l.body(f))
            .when_some(name_err.clone().or(role_err.clone()), |l, e| {
                l.status(crate::ui::native::sheet::sheet_status_error(e, cx))
            })
            .buttons(sheet_actions(
                "invite",
                s::INVITE_CREATE,
                busy || off,
                move |_, cx| submit.update(cx, |f, cx| f.submit(cx)),
                cx,
            ))
            .into_any_element()
    }
}

/// Opens a form sheet holding `form`; Return runs `submit`, the first field
/// takes the focus once. On the step that shows what was `created` once
/// (a code, a credential) Return is 完成, the default button there, and Esc
/// does not close the sheet: only 完成 throws the once-only text away.
fn open_form_sheet<V: Render>(
    form: Entity<V>,
    width: SheetWidth,
    floor: gpui::Pixels,
    first_field: impl Fn(&V) -> Option<Entity<InputState>> + 'static,
    created: impl Fn(&V) -> bool + Clone + 'static,
    submit: impl Fn(&mut V, &mut Context<V>) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let first = std::cell::Cell::new(true);
    widgets::open_sheet(window, cx, width, floor, move |dialog, window, cx| {
        if first.replace(false)
            && let Some(field) = first_field(form.read(cx))
        {
            field.read(cx).focus_handle(cx).focus(window, cx);
        }
        let (ok, submit, on_created) = (form.clone(), submit.clone(), created.clone());
        // Esc is refused on the created step (the sheet keeps its keys:
        // without them Return would be dead too).
        let (kept, is_created) = (form.clone(), created.clone());
        dialog
            .on_cancel(move |_, _, cx| !is_created(kept.read(cx)))
            .on_ok(move |_, _, cx| {
                ok.update(cx, |f, cx| {
                    let done = on_created(f);
                    submit(f, cx);
                    done
                })
            })
            .child(form.clone())
    });
}

pub fn open_invite(services: Services, window: &mut Window, cx: &mut App) -> Entity<InviteForm> {
    let form = cx.new(|cx| InviteForm::new(services, window, cx));
    open_form_sheet(
        form.clone(),
        SheetWidth::Form,
        px(470.),
        |f| (f.created.is_none()).then(|| f.name.clone()),
        |f| f.created.is_some(),
        |f, cx| f.submit(cx),
        window,
        cx,
    );
    form
}

// --- AI member ---

/// A runner as the sheet compares it: trimmed, no empty labels, repo or
/// branch.
fn clean_runner(r: &RunnerSetup) -> RunnerSetup {
    let text = |t: &Option<String>| {
        t.as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let (machine_id, machine_ids) = RunnerSetup::canonical_machines(r.selected_machines());
    RunnerSetup {
        runtime: r.runtime.trim().to_string(),
        labels: r
            .labels
            .iter()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        repo: text(&r.repo),
        base_branch: text(&r.base_branch),
        machine_id,
        machine_ids,
        model: text(&r.model),
        effort: text(&r.effort),
    }
}

/// One 运行方式 a computer reports, as the add-member sheet lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeOption {
    pub runtime: String,
    /// "Claude Code", "Codex", else the configured name.
    pub name: String,
    /// Not signed in on any computer that has it, as far as they say.
    pub signed_out: bool,
}

impl RuntimeOption {
    pub fn text(&self) -> String {
        if self.signed_out {
            fill(s::RUNNER_RUNTIME_SIGNED_OUT, &[("name", &self.name)])
        } else {
            self.name.clone()
        }
    }
}

/// The 运行方式 of the picked computers, else of every computer, in the order they report
/// them. Two that people know by the same name keep their configured names after it.
pub fn runtime_options(
    machines: &[MachineInfo],
    picked: &[String],
    logins: &std::collections::HashMap<String, Vec<chat_core::proto::monitor::MonitorCli>>,
) -> Vec<RuntimeOption> {
    let mut out: Vec<RuntimeOption> = Vec::new();
    for m in machines
        .iter()
        .filter(|m| picked.is_empty() || picked.iter().any(|id| id == &m.id))
    {
        for c in &m.clis {
            let login = logins
                .get(&m.id)
                .and_then(|l| l.iter().find(|x| x.runtime == c.runtime))
                .map(|x| x.login.as_str());
            // Signed out here; signed in (or not known to be out) anywhere clears the mark.
            let out_here = login == Some("logged_out");
            match out.iter_mut().find(|o| o.runtime == c.runtime) {
                Some(o) => o.signed_out &= out_here,
                None => out.push(RuntimeOption {
                    runtime: c.runtime.clone(),
                    name: crate::views::admin::cli_name(&c.kind, &c.runtime),
                    signed_out: out_here,
                }),
            }
        }
    }
    let names: Vec<String> = out.iter().map(|o| o.name.clone()).collect();
    for o in &mut out {
        if names.iter().filter(|n| **n == o.name).count() > 1 && o.name != o.runtime {
            o.name = format!("{} · {}", o.name, o.runtime);
        }
    }
    out
}

/// The models and 思考强度 a runtime offers on the computers that can run the member: the
/// picked computers only, else every computer that has the runtime. Models keep their first
/// report; efforts are the union in order.
pub(super) fn cli_choices(
    machines: &[MachineInfo],
    runtime: &str,
    picked: &[String],
) -> (Vec<ModelChoice>, Vec<String>) {
    let mut models: Vec<ModelChoice> = Vec::new();
    let mut efforts: Vec<String> = Vec::new();
    let clis = machines
        .iter()
        .filter(|m| picked.is_empty() || picked.iter().any(|id| id == &m.id))
        .flat_map(|m| m.clis.iter())
        .filter(|c| c.runtime == runtime);
    for c in clis {
        for m in &c.models {
            if !models.iter().any(|x| x.id == m.id) {
                models.push(m.clone());
            }
        }
        for e in &c.efforts {
            if !efforts.contains(e) {
                efforts.push(e.clone());
            }
        }
    }
    (models, efforts)
}

/// The model and 思考强度 a member saves: its own only while 单独设置模型 is on; off, none,
/// so the team's setting is the one that runs.
pub(super) fn own_model_choice(
    own: bool,
    model: Option<String>,
    effort: Option<String>,
) -> (Option<String>, Option<String>) {
    if own { (model, effort) } else { (None, None) }
}

/// The 思考强度 levels for a model: its own list, else the runtime's. With no model picked,
/// the default model's.
pub(super) fn effort_options(
    models: &[ModelChoice],
    efforts: &[String],
    model: Option<&str>,
) -> Vec<String> {
    let chosen = match model {
        Some(id) => models.iter().find(|m| m.id == id),
        None => models.iter().find(|m| m.is_default),
    };
    match chosen {
        Some(m) if !m.efforts.is_empty() => m.efforts.clone(),
        _ => efforts.to_vec(),
    }
}

pub(super) fn model_text(m: &ModelChoice) -> String {
    m.name.clone().unwrap_or_else(|| m.id.clone())
}

/// 默认, with the default model's name when a computer said which it is.
pub(super) fn default_model_text(models: &[ModelChoice]) -> String {
    match models.iter().find(|m| m.is_default) {
        Some(m) => s::RUNNER_MODEL_DEFAULT_NAMED.replace("{name}", &model_text(m)),
        None => s::RUNNER_MODEL_DEFAULT.to_string(),
    }
}

/// A 思考强度 level in words; one this build does not know shows as the CLI spells it.
pub(crate) fn effort_text(e: &str) -> String {
    match e {
        "minimal" => s::EFFORT_MINIMAL,
        "low" => s::EFFORT_LOW,
        "medium" => s::EFFORT_MEDIUM,
        "high" => s::EFFORT_HIGH,
        "xhigh" => s::EFFORT_XHIGH,
        "max" => s::EFFORT_MAX,
        "ultra" => s::EFFORT_ULTRA,
        other => return other.to_string(),
    }
    .to_string()
}

/// Whose AI member `m` is, as its row says it under the name: 你的, or "{name}的". Nothing for
/// a person, the team's AI member, or one person alone.
pub fn whose_bot(
    m: &Member,
    me: Option<&str>,
    solo: bool,
    name: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let owner = m.owner_id.as_deref().filter(|_| m.is_bot() && !solo)?;
    if Some(owner) == me {
        return Some(s::MEMBER_OWNED_BY_ME.to_string());
    }
    Some(fill(s::MEMBER_OWNED_BY, &[("name", &name(owner)?)]))
}

/// Who looks at 在哪台电脑干活 (design-roles 3.9): this computer's id, my id, and whether one
/// person uses the server (then nothing says 团队 or 我的).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlaceView<'a> {
    pub this: Option<&'a str>,
    pub me: Option<&'a str>,
    pub solo: bool,
    /// Usable (design-personal-ai 3.1): the AI member belongs to this person, so it works only
    /// on his own computers: no 任意 choice and no team computer.
    pub only: Option<&'a str>,
}

impl<'a> PlaceView<'a> {
    pub fn of(services: &Services, this: Option<&'a str>, me: Option<&'a str>) -> Self {
        Self {
            this,
            me,
            solo: super::solo(services),
            only: None,
        }
    }

    /// The same view for an AI member of `owner`'s own.
    pub fn only(self, owner: Option<&'a str>) -> Self {
        Self {
            only: owner,
            ..self
        }
    }
}

/// The computers an AI member of `owner`'s own may work on: his own.
pub fn own_computers<'a>(machines: &'a [MachineInfo], owner: &str) -> Vec<&'a MachineInfo> {
    machines
        .iter()
        .filter(|m| m.owner_id.as_deref() == Some(owner))
        .collect()
}

/// One choice in 在哪台电脑干活: `id == None` means any computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceOption {
    pub id: Option<String>,
    pub label: String,
    pub meta: Option<String>,
}

fn single_machine_label(id: &str, machines: &[MachineInfo], v: PlaceView) -> String {
    match machines.iter().find(|m| m.id == id) {
        Some(m) if v.this == Some(id) => fill(s::RUNNER_MACHINE_THIS, &[("name", &m.name)]),
        Some(m) if v.solo => m.name.clone(),
        Some(m) => match m.ownership(v.me) {
            Ownership::Team => fill(s::BOT_PLACE_TEAM_SUFFIX, &[("name", &m.name)]),
            Ownership::Mine => fill(s::BOT_PLACE_MINE_SUFFIX, &[("name", &m.name)]),
            Ownership::Theirs => m.name.clone(),
        },
        None => s::RUNNER_MACHINE_GONE.to_string(),
    }
}

/// How 在哪台电脑干活 names the current selection: any computer, a single computer, or a summary
/// when multiple computers are picked.
pub fn machine_choice_text(picked: &[String], machines: &[MachineInfo], v: PlaceView) -> String {
    match picked {
        [] if v.only.is_some() => s::BOT_PLACE_PICK.to_string(),
        [] => if v.solo {
            s::RUNNER_MACHINE_ANY
        } else {
            s::BOT_PLACE_ANY_TEAM
        }
        .to_string(),
        [only] => single_machine_label(only, machines, v),
        many => {
            let first = machines
                .iter()
                .find(|m| m.id == many[0])
                .map(|m| m.name.as_str())
                .unwrap_or(s::RUNNER_MACHINE_GONE);
            fill(
                s::BOT_PLACE_MULTI,
                &[("first", first), ("n", &many.len().to_string())],
            )
        }
    }
}

/// The choices of 在哪台电脑干活 (design-roles 3.9): any computer, any picked ones no longer
/// in the list, then the team's computers and my own. Other people's own computers are theirs
/// to place AI members on (the server refuses it, `machine.not_yours`).
pub fn placement_options(
    picked: &[String],
    machines: &[MachineInfo],
    v: PlaceView,
) -> Vec<PlaceOption> {
    // An AI member of somebody's own has no 任意: it must be on his computers.
    let mut options = if v.only.is_some() {
        vec![]
    } else {
        vec![PlaceOption {
            id: None,
            label: machine_choice_text(&[], machines, v),
            meta: None,
        }]
    };
    for id in picked {
        if !machines.iter().any(|m| &m.id == id) {
            options.push(PlaceOption {
                id: Some(id.clone()),
                label: single_machine_label(id, machines, v),
                meta: None,
            });
        }
    }
    options.extend(
        machines
            .iter()
            .filter(|m| match v.only {
                Some(owner) => m.owner_id.as_deref() == Some(owner),
                None => m.ownership(v.me) != Ownership::Theirs,
            })
            .map(|m| PlaceOption {
                id: Some(m.id.clone()),
                label: single_machine_label(&m.id, machines, v),
                meta: super::machines::machine_summary_meta(m),
            }),
    );
    options
}

/// The picked computer when it belongs to somebody else: the choice is theirs, so the sheet
/// shows it read-only with [`s::BOT_PINNED_OTHER_HINT`].
pub fn pinned_elsewhere<'a>(
    picked: &[String],
    machines: &'a [MachineInfo],
    me: Option<&str>,
) -> Option<&'a MachineInfo> {
    picked.iter().find_map(|id| {
        machines
            .iter()
            .find(|m| &m.id == id && m.ownership(me) == Ownership::Theirs)
    })
}

/// A stored placement this sheet may not end: the member sits on somebody else's own computer,
/// or the computers have not loaded, so that cannot be ruled out yet. 工作方式 stays put then;
/// switching to 外部接入 would take the member off a computer that is its owner's to change.
pub fn placement_locked(
    stored: &[String],
    machines: &[MachineInfo],
    machines_loaded: bool,
    me: Option<&str>,
) -> bool {
    !stored.is_empty() && (!machines_loaded || pinned_elsewhere(stored, machines, me).is_some())
}

/// The line under 运行方式 when the picked one is signed out: on the picked computer, or on
/// every computer when none (or multiple) is picked.
pub fn signed_out_hint(name: &str, machine: Option<&str>) -> String {
    match machine {
        Some(machine) => fill(
            s::RUNNER_RUNTIME_SIGNED_OUT_HINT,
            &[("name", name), ("machine", machine)],
        ),
        None => fill(s::RUNNER_RUNTIME_SIGNED_OUT_ANY_HINT, &[("name", name)]),
    }
}

/// The line under 在哪台电脑干活: explains multi-computer selection in plain Chinese, my own
/// computer semantics, or somebody else's pinned placement.
pub fn placement_hint(
    picked: &[String],
    machines: &[MachineInfo],
    v: PlaceView,
    person: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    // design-personal-ai: someone's own AI member takes work from anyone on his computers.
    if let Some(owner) = v.only {
        if picked.is_empty() {
            return None;
        }
        if Some(owner) == v.me {
            return Some(s::BOT_PLACE_OWN_HINT.to_string());
        }
        let who = person(owner).unwrap_or_default();
        return Some(fill(s::BOT_PLACE_OWN_OTHER_HINT, &[("person", &who)]));
    }
    if !v.solo
        && let Some(other) = pinned_elsewhere(picked, machines, v.me)
    {
        let who = other
            .owner_id
            .as_deref()
            .and_then(person)
            .unwrap_or_default();
        return Some(fill(s::BOT_PINNED_OTHER_HINT, &[("person", &who)]));
    }
    if picked.len() >= 2 {
        let names = picked
            .iter()
            .map(|id| {
                machines
                    .iter()
                    .find(|m| &m.id == id)
                    .map(|m| m.name.as_str())
                    .unwrap_or(s::RUNNER_MACHINE_GONE)
            })
            .collect::<Vec<_>>()
            .join("、");
        let mut hint = fill(s::BOT_PLACE_MULTI_HINT, &[("names", &names)]);
        let has_mine = !v.solo
            && picked.iter().any(|id| {
                machines
                    .iter()
                    .find(|m| &m.id == id)
                    .is_some_and(|m| m.ownership(v.me) == Ownership::Mine)
            });
        if has_mine {
            hint.push('\n');
            hint.push_str(s::BOT_PLACE_MINE_MULTI_HINT);
        }
        return Some(hint);
    }
    if v.solo {
        return None;
    }
    let only = picked.first()?;
    let m = machines.iter().find(|m| &m.id == only)?;
    match m.ownership(v.me) {
        Ownership::Mine => Some(s::BOT_PLACE_MINE_HINT.to_string()),
        Ownership::Theirs => {
            let who = person(m.owner_id.as_deref()?).unwrap_or_default();
            Some(fill(s::BOT_PINNED_OTHER_HINT, &[("person", &who)]))
        }
        Ownership::Team => None,
    }
}

/// Toggle `id` in a selected-computer list (preserving order, capping at `MAX_RUNNER_MACHINE_IDS`).
pub(super) fn toggle_machine_id(picked: &[String], id: String) -> Vec<String> {
    let mut next = picked.to_vec();
    if let Some(pos) = next.iter().position(|x| x == &id) {
        next.remove(pos);
    } else if next.len() < chat_core::proto::bots::MAX_RUNNER_MACHINE_IDS {
        next.push(id);
    }
    next
}

/// Shared multi-computer picker control + explanatory hint under 在哪台电脑干活.
#[allow(clippy::too_many_arguments)]
pub(super) fn machine_pool_picker(
    id: impl Into<ElementId>,
    width: SheetWidth,
    picked: &[String],
    machines: &[MachineInfo],
    view: PlaceView,
    person: impl Fn(&str) -> Option<String>,
    on_clear: impl Fn(&mut Window, &mut App) + 'static,
    on_toggle: impl Fn(String, &mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui::AnyElement {
    let id: ElementId = id.into();
    let shown = machine_choice_text(picked, machines, view);
    // An AI member of somebody's own is placed among his computers by whoever edits it.
    let elsewhere = view.only.is_none() && pinned_elsewhere(picked, machines, view.me).is_some();
    let has_any = view.only.is_none();
    let place_hint = placement_hint(picked, machines, view, person);

    let control: gpui::AnyElement = if elsewhere {
        // Somebody else's computer: a set value that cannot be changed
        // here is the same select, disabled (2.8).
        disabled_push(widgets::popup_fill(id, shown, false, width, cx), true, cx).into_any_element()
    } else {
        let options = placement_options(picked, machines, view);
        let picked_set = picked.to_vec();
        let on_clear = std::rc::Rc::new(on_clear);
        let on_toggle = std::rc::Rc::new(on_toggle);
        let popover_id = ElementId::Name(format!("{id}-popover").into());
        Popover::new(popover_id)
            .anchor(gpui::Anchor::TopLeft)
            .appearance(false)
            .trigger_style(StyleRefinement::default().w_full())
            .trigger(widgets::popup_fill(id, shown, false, width, cx))
            .content(move |_, _window, cx| {
                let k = native_colors(cx);
                let pop = cx.entity();
                let mut rows = options.iter().enumerate().peekable();
                let mut list = div()
                    .id("machine-pool-options")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col();
                let any_row = rows.next_if(|_| has_any).map(|(_, opt)| {
                    let on_clear = on_clear.clone();
                    let pop = pop.clone();
                    div()
                        .id("machine-pool-any")
                        .rounded(metrics::MENU_ROW_RADIUS)
                        .cursor_pointer()
                        .hover(|s| s.bg(k.fill_hover))
                        .on_click(move |_, window, cx| {
                            on_clear(window, cx);
                            pop.update(cx, |st, cx| st.dismiss(window, cx));
                        })
                        .child(MenuRow::new(opt.label.clone()).checked(picked_set.is_empty()))
                });
                for (ix, opt) in rows {
                    let Some(mid) = opt.id.clone() else {
                        continue;
                    };
                    let checked = picked_set.iter().any(|x| x == &mid);
                    let on_toggle = on_toggle.clone();
                    list = list.child(
                        div()
                            .id(("machine-pool-row", ix))
                            .flex_none()
                            .h(tokens::height::SM)
                            .px(metrics::MENU_ROW_PAD)
                            .rounded(metrics::MENU_ROW_RADIUS)
                            .flex()
                            .items_center()
                            .gap(tokens::space::S8)
                            .cursor_pointer()
                            .hover(|s| s.bg(k.fill_hover))
                            .on_click(move |_, window, cx| {
                                on_toggle(mid.clone(), window, cx);
                            })
                            .child(NativeCheckbox::new(("machine-pool-check", ix), checked))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .n_body()
                                    .text_color(k.label)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(opt.label.clone()),
                            )
                            .when_some(opt.meta.clone(), |d, meta| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .pl(tokens::space::S12)
                                        .n_footnote()
                                        .text_color(k.secondary)
                                        .whitespace_nowrap()
                                        .child(meta),
                                )
                            }),
                    );
                }
                menu_surface(cx)
                    .min_w(form_field_width(width))
                    .max_w(px(460.))
                    .when_some(any_row, |m, r| m.child(r).child(menu_separator(false, cx)))
                    .child(list)
            })
            .into_any_element()
    };

    match place_hint {
        Some(hint) => div()
            .w_full()
            .flex()
            .flex_col()
            .gap(tokens::space::S4)
            .child(control)
            .child(widgets::quiet(hint, cx))
            .into_any_element(),
        None => control,
    }
}

/// What a save of the edit sheet sends: the name and 岗位 only when they
/// changed, the runner set when it changed and removed when it was switched
/// off.
pub fn bot_edit(
    before_name: &str,
    before_role: Option<&str>,
    before_runner: Option<&RunnerSetup>,
    name: &str,
    role: &str,
    runner: Option<&RunnerSetup>,
) -> BotMemberEdit {
    let name = name.trim();
    let role = Some(role.trim()).filter(|r| !r.is_empty());
    let before_role = before_role.map(str::trim).filter(|r| !r.is_empty());
    let runner = match (before_runner.map(clean_runner), runner.map(clean_runner)) {
        (Some(_), None) => Some(RunnerChange::Remove),
        (before, Some(after)) if before.as_ref() != Some(&after) => Some(RunnerChange::Set(after)),
        _ => None,
    };
    BotMemberEdit {
        name: (name != before_name.trim()).then(|| name.to_string()),
        role: (role != before_role).then(|| role.map(str::to_string)),
        runner,
    }
}

/// The runner of the member being edited, as it loads.
#[derive(Clone, Debug, PartialEq)]
enum RunnerLoad {
    Loading,
    Failed(SharedString),
    Loaded(Option<RunnerSetup>),
}

/// The AI member the sheet edits, as it was when the sheet opened.
struct BotEditing {
    member_id: String,
    name: String,
    role: Option<String>,
    runner: RunnerLoad,
}

/// The 添加 AI 成员 sheet: name and 岗位, the look, then either an outside
/// credential (shown once) or work on the team's computers. The same sheet
/// edits an AI member: name, 岗位 and how it works.
pub struct BotForm {
    services: Services,
    name: Entity<InputState>,
    role: Entity<InputState>,
    runner: bool,
    labels: Entity<InputState>,
    runtime: Entity<InputState>,
    repo: Entity<InputState>,
    branch: Entity<InputState>,
    /// The team's computers, for 在哪台电脑干活 and 运行方式.
    machines: Vec<MachineInfo>,
    /// How the read of `machines` stands.
    machines_load: MachinesLoad,
    /// A screenshot scene set the computers: the server's list does not replace them.
    machines_fixed: bool,
    /// The sign-ins of each online computer's CLIs (its monitor), by computer id: 运行方式
    /// marks the ones that are not signed in.
    logins: std::collections::HashMap<String, Vec<chat_core::proto::monitor::MonitorCli>>,
    /// This Mac's machine id, marked 这台电脑 in the list.
    this_machine: Option<String>,
    /// The computers picked to run this member; empty = any free computer.
    machines_picked: Vec<String>,
    /// The computer was picked by hand (or loaded from the member): this computer is no
    /// longer the default.
    machine_chosen: bool,
    /// The model picked from the computers' list; `None` = the CLI's default.
    model: Option<String>,
    /// The model typed when no computer reported a list.
    model_input: Entity<InputState>,
    /// 思考强度 picked; `None` = the CLI's default.
    effort: Option<String>,
    /// 高级 › 单独设置模型 is on: the member's own model and 思考强度 win over the team's.
    /// Off, the member saves none and follows the team's setting.
    own_model: bool,
    /// The character picked by hand; until then [`default_character`] for the typed name.
    character: Option<CharacterId>,
    status: Status,
    created: Option<BotCreated>,
    done: widgets::DoneStep,
    /// Set when the sheet edits an existing AI member.
    editing: Option<BotEditing>,
    /// I am an admin: any AI member, on any computer. Otherwise the sheet adds or edits an AI
    /// member of my own (design-personal-ai 3.1).
    admin: bool,
    /// Usable: the person the AI member belongs to (归谁); `None` = the team's. A member who is
    /// not an admin adds his own, so it is always him then.
    owner: Option<String>,
    /// The window the sheet is in: a saved edit closes it.
    window: gpui::AnyWindowHandle,
    /// The scroll of the sheet's body.
    scroll: gpui::ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

/// The team's computers of the AI member sheet as they load.
enum MachinesLoad {
    Loading,
    Failed(gpui::SharedString),
    Loaded,
}

impl BotForm {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this_machine = services.provider.this_machine_id();
        let admin = i_am_owner(&services);
        let me = super::my_id(&services);
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = input(s::BOT_NAME_PLACEHOLDER, window, cx);
        // The roster's character follows the name as it is typed.
        let role = input(s::ROLE_PLACEHOLDER, window, cx);
        let runtime = input(s::RUNNER_RUNTIME_PLACEHOLDER, window, cx);
        let model_input = input(s::RUNNER_MODEL_PLACEHOLDER, window, cx);
        let notify =
            |_: &mut Self, _: Entity<InputState>, e: &InputEvent, cx: &mut Context<Self>| {
                if matches!(e, InputEvent::Change) {
                    cx.notify();
                }
            };
        let subscriptions = vec![
            cx.subscribe(&name, notify),
            cx.subscribe(&role, notify),
            cx.subscribe(&runtime, notify),
            cx.subscribe(&model_input, notify),
        ];
        let mut form = Self {
            name,
            role,
            labels: input(s::RUNNER_LABELS_PLACEHOLDER, window, cx),
            runtime,
            repo: input(s::RUNNER_REPO_PLACEHOLDER, window, cx),
            branch: input(s::RUNNER_BRANCH_PLACEHOLDER, window, cx),
            services,
            // My own AI member always works on my computer.
            runner: !admin,
            machines: Vec::new(),
            machines_load: MachinesLoad::Loading,
            machines_fixed: false,
            logins: Default::default(),
            this_machine,
            machines_picked: Vec::new(),
            machine_chosen: false,
            model: None,
            model_input,
            effort: None,
            own_model: false,
            character: None,
            status: Status::Idle,
            created: None,
            done: widgets::DoneStep::new(cx),
            editing: None,
            admin,
            owner: if admin { None } else { me },
            window: window.window_handle(),
            scroll: gpui::ScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        form.load_machines(cx);
        form
    }

    /// Shows the sheet as when the computers did not load (self-test scenes).
    pub fn show_machines_failed(&mut self, cx: &mut Context<Self>) {
        self.machines.clear();
        self.machines_load =
            MachinesLoad::Failed(widgets::error_text(crate::data::AdminError::Offline).into());
        cx.notify();
    }

    /// Reads the team's computers: the placement and 运行方式 choices come from them. A
    /// failed read says so with 重试; it never looks like a team with no computer.
    fn load_machines(&mut self, cx: &mut Context<Self>) {
        self.machines_load = MachinesLoad::Loading;
        let machines = self.services.provider.machines();
        cx.spawn(async move |this, cx| {
            let result = answer(machines).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(_) if this.machines_fixed => {}
                    Ok(list) => {
                        this.machines = list;
                        this.machines_load = MachinesLoad::Loaded;
                        this.this_machine = this.services.provider.this_machine_id();
                        this.default_to_this_computer();
                        this.load_logins(cx);
                    }
                    Err(e) => {
                        this.machines_load = MachinesLoad::Failed(widgets::error_text(e).into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// The sheet as a team with no computer sees it, for a screenshot scene.
    pub fn preview_no_computers(&mut self, cx: &mut Context<Self>) {
        self.machines.clear();
        self.logins.clear();
        self.machines_picked.clear();
        self.machines_load = MachinesLoad::Loaded;
        self.machines_fixed = true;
        self.runner = true;
        cx.notify();
    }

    /// 在电脑上工作 with no computer connected: nothing can run this member
    /// yet. The compact empty (2.13) as the group of the section says so,
    /// with the way to the 电脑 page (the sheet closes; what was typed is
    /// short).
    fn no_computer_notice(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        (matches!(self.machines_load, MachinesLoad::Loaded) && self.machines.is_empty()).then(
            || {
                let services = self.services.clone();
                let open = push_button(
                    "bot-no-computer-open",
                    s::BOT_NO_COMPUTER_OPEN,
                    PushStyle::Ghost,
                    PushSize::Small,
                    cx,
                )
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    super::open_page(services.clone(), super::Page::Machines, cx);
                });
                sheet_form()
                    .child(widgets::list_empty(
                        ui::Sym::Computer,
                        s::BOT_NO_COMPUTER,
                        Some(open.into_any_element()),
                        cx,
                    ))
                    .into_any_element()
            },
        )
    }

    /// The person whose own computers are the only choices: the AI member's owner.
    fn only(&self) -> Option<&str> {
        self.owner.as_deref()
    }

    /// 归谁 picked (admins adding an AI member): the computer choice starts again.
    pub fn set_owner(&mut self, owner: Option<String>, cx: &mut Context<Self>) {
        if !self.admin || self.editing.is_some() || self.owner == owner {
            return;
        }
        self.owner = owner;
        self.machines_picked.clear();
        self.machine_chosen = false;
        self.default_to_this_computer();
        cx.notify();
    }

    /// An AI member of somebody's own needs one of his computers picked.
    fn needs_machine(&self) -> bool {
        self.runner && self.only().is_some() && self.machines_picked.is_empty()
    }

    /// 添加电脑 from the sheet: the list loads again once the computer is added.
    fn add_computer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = super::machines::open_add_machine(self.services.clone(), window, cx);
        cx.observe(&form, |this, form, cx| {
            if form.read(cx).created().is_some() {
                this.load_machines(cx);
            }
        })
        .detach();
    }

    /// 用这台电脑 from the sheet (after the screen that says what it means).
    fn use_this_computer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity().downgrade();
        let alone = super::solo(&self.services);
        super::machine_actions::open_use_this(
            alone,
            move |cx| {
                let _ = me.update(cx, |f, cx| {
                    let reply = f.services.provider.use_this_mac();
                    f.status = Status::Busy(s::THIS_MAC_SETTING_UP.into());
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        let result = answer(reply).await;
                        let _ = this.update(cx, |f, cx| {
                            f.status = match result {
                                Ok(()) => Status::Idle,
                                Err(e) => Status::from_error(e),
                            };
                            f.load_machines(cx);
                        });
                    })
                    .detach();
                });
            },
            window,
            cx,
        );
    }

    /// Turns the sheet into the edit sheet of `member` and loads its runner.
    fn edit(&mut self, member: &Member, window: &mut Window, cx: &mut Context<Self>) {
        let role = member.role.clone().unwrap_or_default();
        self.name
            .update(cx, |st, cx| st.set_value(member.name.clone(), window, cx));
        self.role
            .update(cx, |st, cx| st.set_value(role, window, cx));
        self.owner = member.owner_id.clone();
        self.editing = Some(BotEditing {
            member_id: member.id.clone(),
            name: member.name.clone(),
            role: member.role.clone(),
            runner: RunnerLoad::Loading,
        });
        self.load_runner(window, cx);
    }

    /// Whether the sheet edits an existing member.
    pub fn editing(&self) -> bool {
        self.editing.is_some()
    }

    /// Whether the edited member's runner is in.
    pub fn runner_loaded(&self) -> bool {
        self.editing
            .as_ref()
            .is_some_and(|e| matches!(e.runner, RunnerLoad::Loaded(_)))
    }

    fn load_runner(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.as_mut() else {
            return;
        };
        editing.runner = RunnerLoad::Loading;
        let reply = self.services.provider.bot_runner(&editing.member_id);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(runner) => {
                        this.fill_runner(runner.as_ref(), window, cx);
                        if let Some(e) = this.editing.as_mut() {
                            e.runner = RunnerLoad::Loaded(runner);
                        }
                    }
                    Err(e) => {
                        if let Some(editing) = this.editing.as_mut() {
                            editing.runner = RunnerLoad::Failed(widgets::error_text(e).into());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn fill_runner(
        &mut self,
        r: Option<&RunnerSetup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.runner = r.is_some();
        let Some(r) = r else { return };
        let set = |input: &Entity<InputState>, text: String, window: &mut Window, cx: &mut App| {
            input.update(cx, |st, cx| st.set_value(text, window, cx));
        };
        set(&self.runtime, r.runtime.clone(), window, cx);
        set(&self.labels, r.labels.join(", "), window, cx);
        self.machines_picked = r.selected_machines();
        self.machine_chosen = true;
        self.model = r.model.clone();
        self.effort = r.effort.clone();
        self.own_model = r.model.is_some() || r.effort.is_some();
        set(
            &self.model_input,
            r.model.clone().unwrap_or_default(),
            window,
            cx,
        );
        set(&self.repo, r.repo.clone().unwrap_or_default(), window, cx);
        set(
            &self.branch,
            r.base_branch.clone().unwrap_or_default(),
            window,
            cx,
        );
    }

    /// Reads which CLIs of each online computer are signed in (owners only: a failed read
    /// leaves the list unmarked).
    fn load_logins(&mut self, cx: &mut Context<Self>) {
        let day = crate::views::admin::day_start();
        for m in self
            .machines
            .iter()
            .filter(|m| m.connected && !m.clis.is_empty())
        {
            let reply = self.services.provider.machine_monitor(&m.id, "15m", day);
            let id = m.id.clone();
            cx.spawn(async move |this, cx| {
                if let Ok(d) = answer(reply).await {
                    let _ = this.update(cx, |this, cx| {
                        this.logins.insert(id, d.clis);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    /// The 运行方式 the picked computers (or any computer) offer.
    fn runtime_options(&self) -> Vec<RuntimeOption> {
        runtime_options(&self.machines, &self.machines_picked, &self.logins)
    }

    /// The 运行方式 the member gets: the one picked, else the only one there is.
    fn runtime_value(&self, cx: &App) -> String {
        let typed = self.value(&self.runtime, cx);
        if !typed.is_empty() {
            return typed;
        }
        match self.runtime_options().as_slice() {
            [only] => only.runtime.clone(),
            _ => String::new(),
        }
    }

    /// A new AI member works on this computer when 用这台电脑 was done here and I may place it
    /// there (design-roles 3.9), until another computer is picked.
    fn default_to_this_computer(&mut self) {
        if self.editing.is_some() || self.machine_chosen {
            return;
        }
        let me = super::my_id(&self.services);
        let only = self.only();
        self.machines_picked = self
            .this_machine
            .clone()
            .filter(|id| {
                self.machines.iter().any(|m| {
                    &m.id == id
                        && match only {
                            Some(owner) => m.owner_id.as_deref() == Some(owner),
                            None => m.ownership(me.as_deref()) != Ownership::Theirs,
                        }
                })
            })
            .into_iter()
            .collect();
    }

    /// 在哪台电脑干活 picked: the hand-typed labels no longer count.
    pub(super) fn pick_machine(
        &mut self,
        id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.machines_picked = id.into_iter().collect();
        self.machine_chosen = true;
        self.labels
            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
        cx.notify();
    }

    /// Toggle one computer in 在哪台电脑干活, clearing the legacy hand-typed labels.
    pub(super) fn toggle_machine(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.machines_picked = toggle_machine_id(&self.machines_picked, id);
        self.machine_chosen = true;
        self.labels
            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
        cx.notify();
    }

    /// The runner the fields describe; `None` when the member does not work
    /// on a machine.
    fn runner_fields(&self, cx: &App) -> Option<RunnerSetup> {
        if !self.runner {
            return None;
        }
        let repo = self.value(&self.repo, cx);
        let branch = self.value(&self.branch, cx);
        let (model, effort) =
            own_model_choice(self.own_model, self.model_value(cx), self.effort.clone());
        let (machine_id, machine_ids) =
            RunnerSetup::canonical_machines(self.machines_picked.clone());
        Some(RunnerSetup {
            runtime: self.runtime_value(cx),
            labels: widgets::split_labels(&self.value(&self.labels, cx)),
            repo: (!repo.is_empty()).then_some(repo),
            base_branch: (!branch.is_empty()).then_some(branch),
            machine_id,
            machine_ids,
            model,
            effort,
        })
    }

    /// The model the sheet shows: picked from the list, or typed when no computer reported one.
    fn model_value(&self, cx: &App) -> Option<String> {
        let (models, _) = cli_choices(
            &self.machines,
            &self.runtime_value(cx),
            &self.machines_picked,
        );
        if models.is_empty() {
            let typed = self.value(&self.model_input, cx);
            (!typed.is_empty()).then_some(typed)
        } else {
            self.model.clone()
        }
    }

    /// Whose own computer the edited member is stored on, when that is somebody else's: only
    /// they can change 工作方式. None while the computers load, or when the name is unknown.
    fn pinned_owner(&self) -> Option<String> {
        let Some(BotEditing {
            runner: RunnerLoad::Loaded(Some(stored)),
            ..
        }) = &self.editing
        else {
            return None;
        };
        let me = super::my_id(&self.services);
        let stored_machines = stored.selected_machines();
        let machine = pinned_elsewhere(&stored_machines, &self.machines, me.as_deref())?;
        let owner = self
            .services
            .provider
            .member(machine.owner_id.as_deref()?)?;
        Some(crate::ui::avatar::name_beside_avatar(&owner.name).to_string())
    }

    /// The edited member's stored placement may not be ended from this sheet.
    fn runner_locked(&self) -> bool {
        let Some(BotEditing {
            runner: RunnerLoad::Loaded(Some(stored)),
            ..
        }) = &self.editing
        else {
            return false;
        };
        placement_locked(
            &stored.selected_machines(),
            &self.machines,
            matches!(self.machines_load, MachinesLoad::Loaded),
            super::my_id(&self.services).as_deref(),
        )
    }

    /// What saving the edit sheet now would change; `None` until the runner
    /// is in.
    fn pending_edit(&self, cx: &App) -> Option<BotMemberEdit> {
        let e = self.editing.as_ref()?;
        let RunnerLoad::Loaded(before) = &e.runner else {
            return None;
        };
        let mut edit = bot_edit(
            &e.name,
            e.role.as_deref(),
            before.as_ref(),
            &self.value(&self.name, cx),
            &self.value(&self.role, cx),
            self.runner_fields(cx).as_ref(),
        );
        if self.runner_locked() && matches!(edit.runner, Some(RunnerChange::Remove)) {
            edit.runner = None;
        }
        Some(edit)
    }

    /// Saves the edit sheet; a saved edit closes it.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.status.busy() {
            return;
        }
        let name = self.value(&self.name, cx);
        let role = self.value(&self.role, cx);
        if name.is_empty() {
            self.status = Status::Failed(s::NAME_REQUIRED.into());
            cx.notify();
            return;
        }
        if let Err(e) = widgets::check_len(&name, 64).and(widgets::check_len(&role, 64)) {
            self.status = Status::Failed(e.into());
            cx.notify();
            return;
        }
        if self.runner && self.runtime_value(cx).is_empty() {
            self.status = Status::Failed(s::RUNNER_RUNTIME_REQUIRED.into());
            cx.notify();
            return;
        }
        if self.needs_machine() {
            return;
        }
        let Some(edit) = self.pending_edit(cx) else {
            return;
        };
        let Some(id) = self.editing.as_ref().map(|e| e.member_id.clone()) else {
            return;
        };
        let handle = self.window;
        if edit.is_empty() {
            let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
            return;
        }
        let reply = self.services.provider.update_bot_member(&id, edit);
        self.status = Status::Busy(s::SAVING.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let saved = result.is_ok();
            let _ = this.update(cx, |this, cx| {
                this.status = match result {
                    Ok(()) => Status::Idle,
                    Err(e) => Status::from_error(e),
                };
                cx.notify();
            });
            if saved {
                let _ = handle.update(cx, |_, window, cx| window.close_dialog(cx));
            }
        })
        .detach();
    }

    /// The character the new member gets: picked by hand, or
    /// [`default_character`] for the name.
    fn chosen_character(&self, cx: &App) -> CharacterId {
        self.character.unwrap_or_else(|| {
            let taken: Vec<CharacterId> = self
                .services
                .provider
                .members()
                .into_iter()
                .filter_map(|m| m.character)
                .collect();
            default_character(&self.value(&self.name, cx), &taken)
        })
    }

    pub fn created(&self) -> Option<&BotCreated> {
        self.created.as_ref()
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Scrolls the sheet's body to its end, the 形象 grid (self-test scenes).
    pub fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    pub fn fill(
        &mut self,
        name: &str,
        runner: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.name
            .update(cx, |st, cx| st.set_value(name.to_string(), window, cx));
        self.runner = runner.is_some();
        if let Some(rt) = runner {
            self.runtime
                .update(cx, |st, cx| st.set_value(rt.to_string(), window, cx));
        }
    }

    fn value(&self, input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().trim().to_string()
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return self.save(cx);
        }
        if self.status.busy() || self.created.is_some() {
            return;
        }
        let name = self.value(&self.name, cx);
        let role = self.value(&self.role, cx);
        if name.is_empty() {
            self.status = Status::Failed(s::NAME_REQUIRED.into());
            cx.notify();
            return;
        }
        if let Err(e) = widgets::check_len(&name, 64).and(widgets::check_len(&role, 64)) {
            self.status = Status::Failed(e.into());
            cx.notify();
            return;
        }
        let runner = self.runner_fields(cx);
        if runner.as_ref().is_some_and(|r| r.runtime.is_empty()) {
            self.status = Status::Failed(s::RUNNER_RUNTIME_REQUIRED.into());
            cx.notify();
            return;
        }
        if self.needs_machine() {
            return;
        }
        let character = Some(self.chosen_character(cx));
        // A member who is not an admin always makes his own: the server knows it is him.
        let owner = self.owner.clone().filter(|_| self.admin);
        let reply = self.services.provider.create_bot_member_for(
            name,
            (!role.is_empty()).then_some(role),
            character,
            runner,
            owner,
        );
        self.status = Status::Busy(s::SAVING.into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(created) => {
                        this.created = Some(created);
                        this.status = Status::Idle;
                    }
                    Err(e) => this.status = Status::from_error(e),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl BotForm {
    /// 归谁 (admins adding an AI member, once other people use the server): the team, or a
    /// person.
    fn owner_row(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.admin || self.editing.is_some() || super::solo(&self.services) {
            return None;
        }
        let people: Vec<(Option<String>, String)> =
            std::iter::once((None, s::BOT_OWNER_TEAM.to_string()))
                .chain(
                    sorted(self.services.provider.members(), None)
                        .into_iter()
                        .filter(|m| !m.is_bot() && !m.deactivated)
                        .map(|m| {
                            let name = crate::ui::avatar::name_beside_avatar(&m.name).to_string();
                            (Some(m.id), name)
                        }),
                )
                .collect();
        let picked = self.owner.clone();
        let shown = people
            .iter()
            .find(|(id, _)| *id == picked)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| s::BOT_OWNER_TEAM.to_string());
        let form = cx.entity();
        let select = widgets::popup_fixed("member-owner", shown, SELECT_WIDTH, window, cx)
            .dropdown_menu(move |menu, _, _| {
                people.iter().fold(menu, |menu, (id, text)| {
                    let (id, form) = (id.clone(), form.clone());
                    menu.item(
                        PopupMenuItem::new(text.clone())
                            .checked(id == picked)
                            .on_click(move |_, _, cx| {
                                form.update(cx, |f, cx| f.set_owner(id.clone(), cx))
                            }),
                    )
                })
            });
        Some(sheet_form_row(s::BOT_OWNER, select, cx))
    }

    /// 在哪台电脑干活 when the owner has no computer of his own: why, and the way to one.
    fn no_computer(&self, cx: &mut Context<Self>) -> gpui::Div {
        let me = super::my_id(&self.services);
        let mine = self.only().is_some() && self.only() == me.as_deref();
        let text = if mine {
            s::BOT_OWN_NO_COMPUTER.to_string()
        } else {
            let who = self
                .only()
                .and_then(|id| self.services.provider.member(id))
                .map(|m| crate::ui::avatar::name_beside_avatar(&m.name).to_string())
                .unwrap_or_default();
            fill(s::BOT_OWNER_NO_COMPUTER, &[("person", &who)])
        };
        let this_mac = mine && self.services.provider.this_mac() == crate::data::ThisMac::NotSetUp;
        let busy = self.status.busy();
        let use_this = this_mac.then(|| {
            let form = cx.entity();
            disabled_push(
                push_button(
                    "member-use-this",
                    s::THIS_INTRO_CONFIRM,
                    PushStyle::Outline,
                    PushSize::Small,
                    cx,
                ),
                busy,
                cx,
            )
            .on_click(move |_, window, cx| form.update(cx, |f, cx| f.use_this_computer(window, cx)))
        });
        let form = cx.entity();
        let add = disabled_push(
            push_button(
                "member-add-computer",
                s::COMPUTER_ADD,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            ),
            busy,
            cx,
        )
        .on_click(move |_, window, cx| form.update(cx, |f, cx| f.add_computer(window, cx)));
        div()
            .flex_1()
            .min_w(px(0.))
            .py(tokens::space::S6)
            .flex()
            .flex_col()
            .items_start()
            .gap(tokens::space::S8)
            .child(widgets::quiet(text, cx).w_full())
            .child(
                div()
                    .flex()
                    .gap(tokens::space::S8)
                    .children(use_this)
                    .child(add),
            )
    }
}

impl Render for BotForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(created) = &self.created {
            let name = created.member.name.clone();
            let layout = SheetLayout::new(fill(s::BOT_CREATED, &[("name", &name)]));
            let layout = match &created.credential {
                Some(credential) => layout
                    .explanation(s::SHOWN_ONCE)
                    .body(secret_row(
                        "bot-credential",
                        s::BOT_CREDENTIAL,
                        credential.expose(),
                        cx,
                    ))
                    .body(widgets::quiet(s::BOT_CREDENTIAL_HINT, cx)),
                None => layout.explanation(fill(s::BOT_RUNNER_READY, &[("name", &name)])),
            };
            let layout = layout.buttons([done_button("bot-done", cx)]);
            return self.done.show(layout, window, cx);
        }
        let busy = self.status.busy();
        let (off, name_err, role_err) =
            name_role_problem(&self.value(&self.name, cx), &self.value(&self.role, cx));
        // Work on the team's computers needs a runtime. With everything else
        // right and the select in sight, the footer says what is still missing.
        let runtime_missing = self.runner && self.runtime_value(cx).is_empty();
        let runtime_hint = (!off
            && runtime_missing
            && self.editing.is_none()
            && matches!(self.machines_load, MachinesLoad::Loaded)
            && !self.machines.is_empty()
            && !self.runtime_options().is_empty()
            && self.no_computer_notice(cx).is_none())
        .then(|| widgets::quiet(s::BOT_RUNTIME_NEEDED, cx));
        // An AI member of somebody's own needs one of his computers.
        let off = off || runtime_missing || self.needs_machine();
        // Editing: the runner loads first; saving needs it in and a change.
        let load = self.editing.as_ref().map(|e| e.runner.clone());
        let runner_ready = !matches!(load, Some(RunnerLoad::Loading | RunnerLoad::Failed(_)));
        let was_runner = matches!(&load, Some(RunnerLoad::Loaded(Some(_))));
        let off =
            off || (self.editing.is_some() && self.pending_edit(cx).is_none_or(|e| e.is_empty()));
        let (mode_page, pick_page, submit, retry) =
            (cx.entity(), cx.entity(), cx.entity(), cx.entity());
        let failed = refusal(
            "bot-failed",
            &self.status,
            if self.editing.is_some() {
                s::BOT_EDIT_FAILED
            } else {
                s::BOT_FAILED
            },
            move |_, cx| retry.update(cx, |f, cx| f.submit(cx)),
            cx,
        );
        use crate::ui::native::{Segment, Segmented, tokens::NativeType as _};
        let k = crate::ui::native::native_colors(cx);
        // A small label over each block of the sheet (2.3, sheet size).
        let section = |text: &'static str| {
            div()
                .pb(tokens::space::S8)
                .n_subheadline()
                .font_weight(crate::theme::MEDIUM_WEIGHT)
                .text_color(k.secondary)
                .child(text)
        };
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(tokens::space::S16)
            .child(
                sheet_form()
                    .child(field_row(
                        s::NAME,
                        "member-name",
                        &self.name,
                        name_err.is_some(),
                        cx,
                    ))
                    .child(field_row(
                        s::ROLE,
                        "member-role",
                        &self.role,
                        role_err.is_some(),
                        cx,
                    ))
                    .children(self.owner_row(window, cx)),
            );
        if self.admin && self.editing.is_none() && self.owner.is_some() {
            body = body.child(
                div()
                    .n_subheadline()
                    .text_color(k.secondary)
                    .child(s::BOT_OWNER_HINT),
            );
        }
        match &load {
            Some(RunnerLoad::Loading) => {
                body = body.child(widgets::list_loading("bot-runner-loading", 2, false, cx));
            }
            Some(RunnerLoad::Failed(text)) => {
                let again = cx.entity();
                body = body.child(widgets::failed_alert(
                    "bot-runner-failed",
                    s::BOT_RUNNER_LOAD_FAILED,
                    Some(text.clone()),
                    Some(widgets::retry_button("bot-runner-retry", cx).on_click(
                        move |_, window, cx| again.update(cx, |f, cx| f.load_runner(window, cx)),
                    )),
                    cx,
                ));
            }
            _ => {}
        }
        // My own AI member always works on my computer: no 工作方式 to choose.
        if runner_ready && self.admin {
            // 工作方式: two choices side by side, the one in effect raised,
            // and one line on what it means under them.
            let hint = if let Some(person) = self.pinned_owner() {
                fill(s::BOT_MODE_LOCKED_HINT, &[("person", &person)])
            } else if self.runner {
                s::BOT_MODE_RUNNER_HINT.to_string()
            } else if was_runner {
                s::BOT_EDIT_EXTERNAL_HINT.to_string()
            } else {
                s::BOT_MODE_EXTERNAL_HINT.to_string()
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .child(section(s::BOT_MODE))
                    .child(
                        div().flex().child(
                            Segmented::new(
                                "bot-mode",
                                [
                                    Segment::Label(s::BOT_MODE_RUNNER.into()),
                                    Segment::Label(s::BOT_MODE_EXTERNAL.into()),
                                ],
                            )
                            .selected(if self.runner { 0 } else { 1 })
                            .disabled(busy || self.runner_locked())
                            .on_change(move |ix, _, cx| {
                                mode_page.update(cx, |f, cx| {
                                    f.runner = ix == 0;
                                    f.status = Status::Idle;
                                    cx.notify();
                                })
                            }),
                        ),
                    )
                    .child(
                        div()
                            .pt(tokens::space::S8)
                            .n_subheadline()
                            .text_color(k.secondary)
                            .child(hint),
                    ),
            );
        }
        if runner_ready && self.runner {
            // 运行方式: what the picked computer (or any computer) reports, by the names
            // people know, marked when not signed in. The only one there is is chosen and
            // not asked; typed only when no computer has reported yet.
            let typed = self.value(&self.runtime, cx);
            let current = self.runtime_value(cx);
            let (models, efforts) = cli_choices(&self.machines, &current, &self.machines_picked);
            let mut known = self.runtime_options();
            // A signed-out only one stays in sight, with its mark.
            let only = matches!(known.as_slice(), [o] if !o.signed_out && (typed.is_empty() || typed == o.runtime));
            if !current.is_empty() && !known.iter().any(|o| o.runtime == current) {
                known.insert(
                    0,
                    RuntimeOption {
                        runtime: current.clone(),
                        // By the name the listed ones have (Claude Code, Codex).
                        name: crate::views::admin::cli_name(&current, &current),
                        signed_out: false,
                    },
                );
            }
            // The picked one cannot work until it is signed in: said under the row.
            let picked_name = match self.machines_picked.as_slice() {
                [only] => self
                    .machines
                    .iter()
                    .find(|m| &m.id == only)
                    .map(|m| m.name.as_str()),
                _ => None,
            };
            let signed_out_hint = known
                .iter()
                .find(|o| o.runtime == current && o.signed_out)
                .map(|o| signed_out_hint(&o.name, picked_name));
            let runtime: Option<gpui::AnyElement> = if only {
                None
            } else if known.is_empty() {
                Some(
                    NativeTextField::new("member-runtime", &self.runtime)
                        .full_width()
                        .into_any_element(),
                )
            } else {
                let input = self.runtime.clone();
                let chosen = known
                    .iter()
                    .find(|o| o.runtime == current)
                    .map(RuntimeOption::text);
                // Nothing chosen yet: 选择 in the placeholder color.
                let unset = chosen.is_none();
                let shown = chosen.unwrap_or_else(|| s::RUNNER_RUNTIME_PICK.to_string());
                let popup =
                    widgets::popup_fill("member-runtime", shown, unset, SheetWidth::List, cx)
                        .dropdown_menu(move |menu, _, _| {
                            let menu = widgets::form_menu(menu, SheetWidth::List);
                            known.iter().fold(menu, |menu, o| {
                                let (rt, input) = (o.runtime.clone(), input.clone());
                                menu.item(
                                    PopupMenuItem::new(o.text())
                                        .checked(rt == current)
                                        .on_click(move |_, window, cx| {
                                            input.update(cx, |st, cx| {
                                                st.set_value(rt.clone(), window, cx)
                                            })
                                        }),
                                )
                            })
                        });
                Some(match signed_out_hint {
                    Some(hint) => div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(tokens::space::S4)
                        .child(popup)
                        .child(widgets::quiet(hint, cx))
                        .into_any_element(),
                    None => popup.into_any_element(),
                })
            };
            // 在哪台电脑干活: any free computer, one or more of the team's, or my own. Picking
            // computers (or 任意) replaces the old hand-typed labels. An AI member placed on
            // somebody else's own computer stays there: that is theirs to change.
            let picked = self.machines_picked.clone();
            let me = super::my_id(&self.services);
            let view = PlaceView::of(&self.services, self.this_machine.as_deref(), me.as_deref())
                .only(self.only());
            // Nobody's computer to pick: the sheet says so and offers to add one.
            let no_computer = matches!(self.machines_load, MachinesLoad::Loaded)
                && picked.is_empty()
                && self
                    .only()
                    .is_some_and(|o| own_computers(&self.machines, o).is_empty());
            let services = self.services.clone();
            let form = cx.entity();
            let (clear_form, toggle_form) = (form.clone(), form.clone());
            // 模型 and 思考强度: what the computers that can run it report.
            let model: gpui::AnyElement = if models.is_empty() {
                NativeTextField::new("member-model", &self.model_input)
                    .full_width()
                    .into_any_element()
            } else {
                let picked = self.model.clone();
                let mut options: Vec<(Option<String>, String)> =
                    vec![(None, default_model_text(&models))];
                if let Some(p) = picked
                    .as_ref()
                    .filter(|p| !models.iter().any(|m| &m.id == *p))
                {
                    options.push((Some(p.clone()), p.clone()));
                }
                options.extend(models.iter().map(|m| (Some(m.id.clone()), model_text(m))));
                let shown = options
                    .iter()
                    .find(|(id, _)| *id == picked)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default();
                let form = form.clone();
                widgets::popup_fill("member-model", shown, false, SheetWidth::List, cx)
                    .dropdown_menu(move |menu, _, _| {
                        let menu = widgets::form_menu(menu, SheetWidth::List);
                        options.iter().fold(menu, |menu, (id, text)| {
                            let (id, form) = (id.clone(), form.clone());
                            menu.item(
                                PopupMenuItem::new(text.clone())
                                    .checked(id == picked)
                                    .on_click(move |_, _, cx| {
                                        form.update(cx, |f, cx| {
                                            f.model = id.clone();
                                            cx.notify();
                                        })
                                    }),
                            )
                        })
                    })
                    .into_any_element()
            };
            let model_id = if models.is_empty() {
                let typed = self.value(&self.model_input, cx);
                (!typed.is_empty()).then_some(typed)
            } else {
                self.model.clone()
            };
            let levels = effort_options(&models, &efforts, model_id.as_deref());
            let effort: Option<gpui::AnyElement> = (!levels.is_empty() || self.effort.is_some())
                .then(|| {
                    let picked = self.effort.clone();
                    let mut options: Vec<(Option<String>, String)> =
                        vec![(None, s::RUNNER_EFFORT_DEFAULT.to_string())];
                    if let Some(p) = picked.as_ref().filter(|p| !levels.contains(p)) {
                        options.push((Some(p.clone()), effort_text(p)));
                    }
                    options.extend(levels.iter().map(|e| (Some(e.clone()), effort_text(e))));
                    let shown = options
                        .iter()
                        .find(|(id, _)| *id == picked)
                        .map(|(_, t)| t.clone())
                        .unwrap_or_default();
                    let form = form.clone();
                    widgets::popup_fill("member-effort", shown, false, SheetWidth::List, cx)
                        .dropdown_menu(move |menu, _, _| {
                            let menu = widgets::form_menu(menu, SheetWidth::List);
                            options.iter().fold(menu, |menu, (id, text)| {
                                let (id, form) = (id.clone(), form.clone());
                                menu.item(
                                    PopupMenuItem::new(text.clone())
                                        .checked(id == picked)
                                        .on_click(move |_, _, cx| {
                                            form.update(cx, |f, cx| {
                                                f.effort = id.clone();
                                                cx.notify();
                                            })
                                        }),
                                )
                            })
                        })
                        .into_any_element()
                });
            let machine = if no_computer {
                self.no_computer(cx).into_any_element()
            } else {
                machine_pool_picker(
                    "member-machine",
                    SheetWidth::List,
                    &picked,
                    &self.machines,
                    view,
                    move |id| {
                        services
                            .provider
                            .member(id)
                            .map(|m| crate::ui::avatar::name_beside_avatar(&m.name).to_string())
                    },
                    move |window, cx| {
                        clear_form.update(cx, |f, cx| f.pick_machine(None, window, cx));
                    },
                    move |id, window, cx| {
                        toggle_form.update(cx, |f, cx| f.toggle_machine(id, window, cx));
                    },
                    cx,
                )
            };
            let machines_loading = matches!(self.machines_load, MachinesLoad::Loading);
            let machines_failed = match &self.machines_load {
                MachinesLoad::Failed(text) => {
                    let again = cx.entity();
                    // The rows of a member being edited follow under it.
                    Some(
                        div()
                            .when(self.editing.is_some(), |d| d.pb(tokens::space::S8))
                            .child(widgets::failed_alert(
                                "bot-machines-failed",
                                s::COMPUTERS_FAILED,
                                Some(text.clone()),
                                Some(widgets::retry_button("bot-machines-retry", cx).on_click(
                                    move |_, _, cx| again.update(cx, |f, cx| f.load_machines(cx)),
                                )),
                                cx,
                            )),
                    )
                }
                _ => None,
            };
            // No computer is connected, or the list did not load: the notice
            // or the Alert stands where the rows would be. A member being
            // edited keeps its rows under it, so what is saved (代码仓库,
            // 基础分支) stays in reach.
            let notice = self.no_computer_notice(cx);
            let nothing_to_set =
                (notice.is_some() || machines_failed.is_some()) && self.editing.is_none();
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(if notice.is_some() && !nothing_to_set {
                        tokens::space::S12
                    } else {
                        gpui::Pixels::ZERO
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(section(s::RUNNER_SECTION))
                            .children(machines_failed)
                            .children(notice),
                    )
                    .children((!nothing_to_set).then(|| {
                        if machines_loading {
                            // The choices come from the computers: no rows until they are read.
                            widgets::list_loading("bot-machines-loading", 2, false, cx)
                        } else {
                            sheet_form()
                                .child(sheet_form_row_wrap(
                                    s::RUNNER_MACHINE,
                                    tokens::height::DEFAULT,
                                    machine,
                                    cx,
                                ))
                                // Without a computer the rest waits until there is one.
                                .when(!no_computer, |f| {
                                    f.children(runtime.map(|r| {
                                        sheet_form_row_wrap(
                                            s::RUNNER_RUNTIME,
                                            tokens::height::DEFAULT,
                                            r,
                                            cx,
                                        )
                                    }))
                                    .child(field_row(
                                        s::RUNNER_REPO,
                                        "member-repo",
                                        &self.repo,
                                        false,
                                        cx,
                                    ))
                                    .child(field_row(
                                        s::RUNNER_BRANCH,
                                        "member-branch",
                                        &self.branch,
                                        false,
                                        cx,
                                    ))
                                })
                                .into_any_element()
                        }
                    })),
            );
            // 高级: the member's own model. Off (the everyday case), the team's setting runs.
            let own = self.own_model;
            let own_form = cx.entity();
            let own_switch = NativeSwitch::new("member-own-model", own)
                .name(s::RUNNER_OWN_MODEL)
                .disabled(busy)
                .on_change(move |v, _, cx| {
                    own_form.update(cx, |f, cx| {
                        f.own_model = v;
                        cx.notify();
                    })
                });
            body = body.children((!nothing_to_set && !no_computer).then(|| {
                div()
                    .flex()
                    .flex_col()
                    .child(section(s::RUNNER_OWN_SECTION))
                    .child(
                        sheet_form()
                            // A switch sits on the group's trailing edge (2.8).
                            .child(sheet_form_row(
                                s::RUNNER_OWN_MODEL,
                                div().w_full().flex().justify_end().child(own_switch),
                                cx,
                            ))
                            .when(own, |f| {
                                f.child(sheet_form_row(s::RUNNER_MODEL, model, cx))
                                    .children(
                                        effort.map(|e| sheet_form_row(s::RUNNER_EFFORT, e, cx)),
                                    )
                            }),
                    )
                    // It explains the off state, so it goes once the switch is on.
                    .when(!own, |d| {
                        d.child(
                            div()
                                .pt(tokens::space::S8)
                                .n_subheadline()
                                .text_color(k.secondary)
                                .child(s::RUNNER_OWN_MODEL_HINT),
                        )
                    })
            }));
        }
        // The look of an existing member changes in its own sheet (更换形象…).
        // A build without the character pack has no looks to pick from.
        if self.editing.is_none() && characters::available() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .child(section(s::BOT_CHARACTER))
                    .child(sheet_form().child(div().p(tokens::space::S12).child(
                        character_picker(
                            "bot-character",
                            Some(self.chosen_character(cx)),
                            picker_tint(
                                &self.value(&self.name, cx),
                                Some(self.chosen_character(cx)),
                                cx,
                            ),
                            busy,
                            move |c, _, cx| {
                                pick_page.update(cx, |f, cx| {
                                    f.character = Some(c);
                                    cx.notify();
                                })
                            },
                            window,
                            cx,
                        ),
                    ))),
            );
        }
        let (title, explanation, default) = match &self.editing {
            Some(e) => (
                fill(s::EDIT_AI_TITLE, &[("name", &one_line(&e.name))]),
                if self.pinned_owner().is_some() {
                    s::EDIT_AI_PINNED_HINT
                } else {
                    s::EDIT_AI_HINT
                },
                common::SAVE,
            ),
            None if !self.admin => (
                s::ADD_AI_TITLE.to_string(),
                s::ADD_AI_OWN_HINT,
                s::BOT_CREATE,
            ),
            None => (s::ADD_AI_TITLE.to_string(), s::ADD_AI_HINT, s::BOT_CREATE),
        };
        SheetLayout::new(title)
            .explanation(explanation)
            .body(
                // The scrollbar shows while the body overflows, so the cut
                // at the bottom reads as a scroll, not as a clipped group.
                // The body takes the height the window has to give.
                widgets::sheet_body_list(
                    "bot-form-body",
                    body,
                    (window.viewport_size().height
                        - widgets::sheet_top(window, cx)
                        - metrics::SHEET_BODY_CHROME
                        - tokens::space::S24)
                        .max(metrics::SHEET_BODY_MAX),
                    &self.scroll,
                ),
            )
            .when_some(failed, |l, f| l.body(f))
            .when_some(name_err.clone().or(role_err.clone()), |l, e| {
                l.status(crate::ui::native::sheet::sheet_status_error(e, cx))
            })
            .when_some(runtime_hint, |l, h| l.status(h))
            .buttons(sheet_actions(
                "bot",
                default,
                busy || off,
                move |_, cx| submit.update(cx, |f, cx| f.submit(cx)),
                cx,
            ))
            .into_any_element()
    }
}

pub fn open_add_bot(services: Services, window: &mut Window, cx: &mut App) -> Entity<BotForm> {
    let form = cx.new(|cx| {
        let mut form = BotForm::new(services, window, cx);
        // A new member works on a computer unless asked otherwise: 外部接入
        // issues a credential, so it is never what a bare 添加 does.
        form.runner = true;
        form
    });
    open_bot_sheet(form, window, cx)
}

/// The edit sheet of an AI member: the 添加 sheet with its name, 岗位 and
/// how it works filled in.
pub fn open_edit_bot(
    services: Services,
    member: &Member,
    window: &mut Window,
    cx: &mut App,
) -> Entity<BotForm> {
    let form = cx.new(|cx| {
        let mut form = BotForm::new(services, window, cx);
        form.edit(member, window, cx);
        form
    });
    open_bot_sheet(form, window, cx)
}

fn open_bot_sheet(form: Entity<BotForm>, window: &mut Window, cx: &mut App) -> Entity<BotForm> {
    open_form_sheet(
        form.clone(),
        SheetWidth::List,
        px(660.),
        |f| (f.created.is_none()).then(|| f.name.clone()),
        |f| f.created.is_some(),
        |f, cx| f.submit(cx),
        window,
        cx,
    );
    form
}

// --- the look of an AI member ---

/// The sheet that changes an AI member's look: click one, it saves at once.
struct CharacterForm {
    services: Services,
    member_id: String,
    name: String,
    selected: Option<CharacterId>,
    /// The member has a photo; picking a character takes it off first.
    has_photo: bool,
    status: Status,
}

impl CharacterForm {
    fn pick(&mut self, c: CharacterId, window: &mut Window, cx: &mut Context<Self>) {
        if self.status.busy() {
            return;
        }
        let provider = self.services.provider.clone();
        let id = self.member_id.clone();
        let removed = self.has_photo.then(|| provider.remove_member_avatar(&id));
        self.selected = Some(c);
        self.status = Status::Busy(s::SAVING.into());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let removed = match removed {
                Some(r) => answer(r).await.map(|_| ()),
                None => Ok(()),
            };
            let result = match removed {
                Ok(()) => answer(provider.set_member_character(&id, Some(c))).await,
                Err(e) => Err(e),
            };
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(_) => window.close_dialog(cx),
                Err(e) => {
                    this.status = Status::from_error(e);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for CharacterForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = cx.entity();
        SheetLayout::new(fill(s::CHANGE_CHARACTER_TITLE, &[("name", &self.name)]))
            .explanation(if self.has_photo {
                s::BOT_CHARACTER_REPLACES_PHOTO
            } else {
                s::BOT_CHARACTER_HINT
            })
            .body(
                character_picker(
                    "member-character",
                    self.selected,
                    picker_tint(&self.name, self.selected, cx),
                    self.status.busy(),
                    move |c, window, cx| page.update(cx, |this, cx| this.pick(c, window, cx)),
                    window,
                    cx,
                )
                // On the sheet's left edge, under the title.
                .justify_start(),
            )
            .when_some(
                match &self.status {
                    Status::Failed(t) => Some(widgets::failed_alert(
                        "character-failed",
                        s::CHARACTER_FAILED,
                        Some(t.clone()),
                        None,
                        cx,
                    )),
                    _ => None,
                },
                |l, f| l.body(f),
            )
            .buttons([push_button(
                "member-character-cancel",
                common::CANCEL,
                PushStyle::Outline,
                PushSize::Regular,
                cx,
            )
            .on_click(|_, window, cx| window.close_dialog(cx))])
    }
}

pub fn open_character(services: Services, member: &Member, window: &mut Window, cx: &mut App) {
    let form = cx.new(|_| CharacterForm {
        services,
        member_id: member.id.clone(),
        name: one_line(&member.name),
        selected: member.character,
        has_photo: member.avatar_url.is_some(),
        status: Status::Idle,
    });
    widgets::open_sheet(
        window,
        cx,
        SheetWidth::List,
        px(420.),
        move |dialog, _, _| dialog.child(form.clone()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(
        runtime: &str,
        models: &[(&str, &[&str], bool)],
        efforts: &[&str],
    ) -> crate::data::CliChoice {
        crate::data::CliChoice {
            runtime: runtime.into(),
            kind: runtime.into(),
            models: models
                .iter()
                .map(|(id, e, d)| ModelChoice {
                    id: (*id).into(),
                    name: None,
                    efforts: e.iter().map(|x| x.to_string()).collect(),
                    is_default: *d,
                })
                .collect(),
            efforts: efforts.iter().map(|x| x.to_string()).collect(),
        }
    }

    fn signed(runtime: &str, login: &str) -> chat_core::proto::monitor::MonitorCli {
        chat_core::proto::monitor::MonitorCli {
            runtime: runtime.into(),
            kind: runtime.into(),
            available: true,
            version: None,
            login: login.into(),
            failed_today: 0,
            method: None,
            email: None,
            plan: None,
            usage: None,
            usage_at: None,
        }
    }

    #[test]
    fn runtimes_are_listed_by_name_with_the_ones_not_signed_in_marked() {
        let a = MachineInfo {
            id: "a".into(),
            clis: vec![cli("claude", &[], &[]), cli("codex", &[], &[])],
            ..Default::default()
        };
        let b = MachineInfo {
            id: "b".into(),
            clis: vec![cli("codex", &[], &[])],
            ..Default::default()
        };
        let all = [a, b];
        let mut logins = std::collections::HashMap::new();
        logins.insert(
            "a".to_string(),
            vec![signed("claude", "logged_in"), signed("codex", "logged_out")],
        );
        let any = runtime_options(&all, &[], &logins);
        assert_eq!(
            any.iter().map(RuntimeOption::text).collect::<Vec<_>>(),
            ["Claude Code", "Codex"],
            "codex is not known to be signed out on b"
        );
        let on_a = runtime_options(&all, &["a".into()], &logins);
        assert_eq!(
            on_a.iter().map(RuntimeOption::text).collect::<Vec<_>>(),
            [
                "Claude Code",
                fill(s::RUNNER_RUNTIME_SIGNED_OUT, &[("name", "Codex")]).as_str()
            ]
        );
        assert_eq!(on_a[1].runtime, "codex");
        // The picked computer's own list: one only.
        let on_b = runtime_options(&all, &["b".into()], &logins);
        assert_eq!(on_b.len(), 1);
        assert_eq!(on_b[0].runtime, "codex");
        // Both picked: same union as all when those are the only computers.
        let both = runtime_options(&all, &["a".into(), "b".into()], &logins);
        assert_eq!(both.len(), 2);
        // Nothing reported: nothing to pick from.
        assert!(runtime_options(&[], &[], &logins).is_empty());
    }

    #[test]
    fn two_runtimes_of_one_kind_keep_their_names() {
        let mut fast = cli("claude-fast", &[], &[]);
        fast.kind = "claude".into();
        let m = MachineInfo {
            id: "a".into(),
            clis: vec![cli("claude", &[], &[]), fast],
            ..Default::default()
        };
        let list = runtime_options(&[m], &[], &Default::default());
        assert_eq!(
            list.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
            ["Claude Code · claude", "Claude Code · claude-fast"]
        );
    }

    #[test]
    fn models_and_efforts_come_from_the_computers_that_can_run_it() {
        let a = MachineInfo {
            id: "a".into(),
            clis: vec![
                cli(
                    "codex",
                    &[("gpt-6-astra", &["low", "max"], true)],
                    &["low", "max"],
                ),
                cli("claude", &[("opus", &[], true)], &["low", "high"]),
            ],
            ..Default::default()
        };
        let b = MachineInfo {
            id: "b".into(),
            clis: vec![cli(
                "codex",
                &[
                    ("gpt-6-astra", &["low"], false),
                    ("gpt-6-sol", &["medium"], false),
                ],
                &["medium"],
            )],
            ..Default::default()
        };
        let all = [a, b];
        let (models, efforts) = cli_choices(&all, "codex", &[]);
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["gpt-6-astra", "gpt-6-sol"]
        );
        assert_eq!(efforts, ["low", "max", "medium"]);
        // A picked computer narrows the list to its own.
        let (only_b, _) = cli_choices(&all, "codex", &["b".into()]);
        assert_eq!(only_b.len(), 2);
        assert!(!only_b[0].is_default);
        // No model picked: the default model's levels; a model without its own: the runtime's.
        assert_eq!(effort_options(&models, &efforts, None), ["low", "max"]);
        assert_eq!(
            effort_options(&models, &efforts, Some("gpt-6-sol")),
            ["medium"]
        );
        let (claude, ce) = cli_choices(&all, "claude", &[]);
        assert_eq!(effort_options(&claude, &ce, Some("opus")), ["low", "high"]);
        assert!(cli_choices(&all, "acp", &[]).0.is_empty());
    }

    #[test]
    fn efforts_and_the_default_model_read_as_words() {
        assert_eq!(effort_text("high"), s::EFFORT_HIGH);
        assert_eq!(effort_text("turbo"), "turbo");
        let m = ModelChoice {
            id: "opus".into(),
            name: None,
            efforts: vec![],
            is_default: true,
        };
        assert_eq!(default_model_text(&[m]), "默认（opus）");
        assert_eq!(default_model_text(&[]), s::RUNNER_MODEL_DEFAULT);
    }

    /// The look grid in a bare window with the app's Tab keys; its root
    /// holds the focus, as the app's windows do.
    struct Grid(gpui::FocusHandle);

    impl Render for Grid {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.0)
                .on_action(|_: &crate::app::FocusNext, window, cx| window.focus_next(cx))
                .on_action(|_: &crate::app::FocusPrev, window, cx| window.focus_prev(cx))
                .child(character_picker(
                    "grid",
                    Some(CharacterId::ALL[3]),
                    gpui::transparent_black(),
                    false,
                    |_, _, _| {},
                    window,
                    cx,
                ))
        }
    }

    /// 单独设置模型 off saves no model of the member's own, so the team's setting runs; on,
    /// the sheet's picks are saved.
    #[test]
    fn the_members_own_model_counts_only_when_it_is_on() {
        let picked = (Some("m-1".to_string()), Some("high".to_string()));
        assert_eq!(
            own_model_choice(false, picked.0.clone(), picked.1.clone()),
            (None, None)
        );
        assert_eq!(
            own_model_choice(true, picked.0.clone(), picked.1.clone()),
            picked
        );
    }

    /// The grid is one Tab stop on the chosen look; the arrow keys walk the
    /// tiles, and Tab stays on the tile the arrows reached (E3, §2.9).
    #[gpui::test]
    fn the_look_grid_is_one_tab_stop(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::app::bind_view_keys(cx);
        });
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                let view = cx.new(|cx| Grid(cx.focus_handle()));
                let root = view.read(cx).0.clone();
                window.focus(&root, cx);
                cx.new(|cx| gpui_base::Root::new(view, window, cx))
            })
            .expect("the window opens")
        });
        let cx = &mut gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        let chosen = cx.update(|window, cx| window.focused(cx));
        assert!(chosen.is_some(), "Tab reaches the grid");
        cx.simulate_keystrokes("tab");
        assert_eq!(
            cx.update(|window, cx| window.focused(cx)),
            chosen,
            "a second Tab finds no other tile"
        );
        cx.simulate_keystrokes("right");
        let next = cx.update(|window, cx| window.focused(cx));
        assert!(next.is_some() && next != chosen, "→ moves to the next tile");
        cx.simulate_keystrokes("left");
        assert_eq!(
            cx.update(|window, cx| window.focused(cx)),
            chosen,
            "← moves back"
        );
        cx.simulate_keystrokes("down");
        let below = cx.update(|window, cx| window.focused(cx));
        assert!(below.is_some() && below != chosen, "↓ moves a row down");
        cx.simulate_keystrokes("tab");
        assert_eq!(
            cx.update(|window, cx| window.focused(cx)),
            below,
            "the reached tile is the grid's Tab stop"
        );
    }

    fn owner(mut m: Member) -> Member {
        m.level = MemberLevel::Owner;
        m
    }

    fn m(id: &str, name: &str, bot: bool, off: bool) -> Member {
        Member {
            id: id.into(),
            kind: if bot {
                MemberKind::Bot
            } else {
                MemberKind::Human
            },
            name: name.into(),
            role: None,
            level: MemberLevel::Member,
            avatar_url: None,
            deactivated: off,
            online: false,
            character: None,
            team_owner: false,
            owner_id: None,
            deleted: false,
        }
    }

    #[test]
    fn order_me_owners_people_bots_then_deactivated() {
        let list = sorted(
            vec![
                m("1", "Zed", false, true),
                m("2", "bot b", true, false),
                m("3", "amy", false, false),
                m("4", "Bob", false, false),
                owner(m("5", "Yan", false, false)),
                owner(m("6", "Wu", false, false)),
                owner(m("7", "Ace bot", true, false)),
                m("8", "Cara", false, false),
            ],
            Some("5"),
        );
        let ids: Vec<_> = list.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["5", "6", "3", "4", "8", "7", "2", "1"]);
    }

    #[test]
    fn a_new_bot_always_gets_a_character() {
        // The roster wins, even when another member uses that look.
        if let Some(c) = characters::roster_character("Jojo") {
            assert_eq!(default_character("Jojo", &[c]), c);
        }
        // A name outside the roster gets the first free look.
        let all = CharacterId::ALL;
        assert_eq!(default_character("新机器人", &[]), all[0]);
        assert_eq!(default_character("新机器人", &[all[0], all[2]]), all[1]);
        // All 26 used: the first one.
        assert_eq!(default_character("新机器人", all), all[0]);
        assert_eq!(default_character("", &all[..25]), all[25]);
    }

    #[test]
    fn spend_limit_is_whole_yuan_or_none() {
        assert_eq!(parse_spend(" "), Ok(None));
        assert_eq!(parse_spend("¥50"), Ok(Some(50)));
        assert_eq!(parse_spend("1,000,000"), Ok(Some(1_000_000)));
        assert_eq!(parse_spend("0"), Err(()));
        assert_eq!(parse_spend("1000001"), Err(()));
        assert_eq!(parse_spend("12.5"), Err(()));
    }

    fn rs(runtime: &str, labels: &[&str], repo: Option<&str>) -> RunnerSetup {
        RunnerSetup {
            runtime: runtime.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            repo: repo.map(str::to_string),
            base_branch: None,
            machine_id: None,
            ..Default::default()
        }
    }

    #[test]
    fn the_computer_choice_reads_as_words() {
        let m = |id: &str, name: &str| MachineInfo {
            id: id.into(),
            name: name.into(),
            labels: Vec::new(),
            connected: true,
            healthy: true,
            last_heartbeat_at: None,
            version: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            active_runs: 0,
            max_parallel_runs: None,
            runtimes: Vec::new(),
            ..Default::default()
        };
        let list = [m("a", "macbook-pro"), m("b", "mac-mini")];
        let alone = |this| PlaceView {
            this,
            me: Some("me"),
            solo: true,
            only: None,
        };
        assert_eq!(
            machine_choice_text(&[], &list, alone(Some("a"))),
            "任意一台空闲电脑"
        );
        assert_eq!(
            machine_choice_text(&["a".into()], &list, alone(Some("a"))),
            "macbook-pro（这台电脑）"
        );
        assert_eq!(
            machine_choice_text(&["b".into()], &list, alone(Some("a"))),
            "mac-mini"
        );
        assert_eq!(
            machine_choice_text(&["a".into(), "b".into()], &list, alone(Some("a"))),
            "macbook-pro 等 2 台"
        );
        assert_eq!(
            machine_choice_text(&["gone".into()], &list, alone(None)),
            "已移除的电脑"
        );
    }

    /// design-roles 3.9: in a team the choice says 团队 or 我的, never lists somebody else's
    /// own computer, and says why an AI member on one stays there.
    #[test]
    fn the_computer_choice_knows_whose_computer_it_is() {
        let m = |id: &str, name: &str, owner: Option<&str>| MachineInfo {
            id: id.into(),
            name: name.into(),
            owner_id: owner.map(str::to_string),
            ..Default::default()
        };
        let list = [
            m("t", "主机", None),
            m("mine", "MacBook", Some("me")),
            m("chen", "iMac", Some("chen")),
        ];
        let team = PlaceView {
            this: None,
            me: Some("me"),
            solo: false,
            only: None,
        };
        let options = placement_options(&[], &list, team);
        let texts: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            texts,
            ["任意一台团队的电脑", "主机（团队）", "MacBook（我的）"]
        );
        assert!(pinned_elsewhere(&["chen".into()], &list, Some("me")).is_some());
        assert!(pinned_elsewhere(&["mine".into()], &list, Some("me")).is_none());
        // 工作方式 is locked on someone else's computer, and until the computers are known.
        assert!(placement_locked(&["chen".into()], &list, true, Some("me")));
        assert!(!placement_locked(&["mine".into()], &list, true, Some("me")));
        assert!(placement_locked(&["mine".into()], &[], false, Some("me")));
        assert!(!placement_locked(&[], &[], false, Some("me")));
        let person = |id: &str| (id == "chen").then(|| "陈晨".to_string());
        assert_eq!(
            placement_hint(&["mine".into()], &list, team, person).as_deref(),
            Some(s::BOT_PLACE_MINE_HINT)
        );
        assert_eq!(
            placement_hint(&["chen".into()], &list, team, person).as_deref(),
            Some("这位成员在陈晨的电脑上，只做陈晨交代的事。只有陈晨能换电脑。")
        );
        assert_eq!(placement_hint(&["t".into()], &list, team, person), None);
        // Multiple computers explain request routing, and note if mine is included.
        let multi_hint = placement_hint(&["t".into(), "mine".into()], &list, team, person)
            .expect("multi-computer hint");
        assert!(multi_hint.contains("主机、MacBook"));
        assert!(multi_hint.contains(s::BOT_PLACE_MINE_MULTI_HINT));
        // One person alone: nothing about whose.
        let alone = PlaceView { solo: true, ..team };
        let options = placement_options(&[], &list, alone);
        assert_eq!(options[0].label, s::RUNNER_MACHINE_ANY);
        assert_eq!(options[2].label, "MacBook");
        assert_eq!(placement_hint(&["mine".into()], &list, alone, person), None);
        // design-personal-ai 3.1: an AI member of my own lists only my computers, no 任意.
        let own = team.only(Some("me"));
        let options = placement_options(&[], &list, own);
        let texts: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(texts, ["MacBook（我的）"]);
        assert_eq!(machine_choice_text(&[], &list, own), s::BOT_PLACE_PICK);
        // An admin choosing for 陈晨 sees 陈晨's computers only.
        let theirs = team.only(Some("chen"));
        let ids: Vec<Option<String>> = placement_options(&[], &list, theirs)
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(ids, vec![Some("chen".to_string())]);
        assert_eq!(own_computers(&list, "chen").len(), 1);
    }

    #[test]
    fn picking_a_computer_is_a_runner_change() {
        let before = rs("claude", &["mac-mini"], None);
        let after = RunnerSetup {
            labels: Vec::new(),
            machine_id: Some("m1".into()),
            ..before.clone()
        };
        let e = bot_edit("Jojo", None, Some(&before), "Jojo", "", Some(&after));
        assert_eq!(e.runner, Some(RunnerChange::Set(after)));
    }

    #[test]
    fn picking_multiple_computers_is_a_runner_change() {
        let before = rs("claude", &[], Some("m1"));
        let mut after = before.clone();
        after.set_selected_machines(vec!["m1".into(), "m2".into()]);
        let e = bot_edit("Jojo", None, Some(&before), "Jojo", "", Some(&after));
        assert_eq!(
            e.runner,
            Some(RunnerChange::Set(RunnerSetup {
                machine_id: None,
                machine_ids: vec!["m1".into(), "m2".into()],
                ..before.clone()
            }))
        );
    }

    #[test]
    fn an_unchanged_edit_sends_nothing() {
        let before = rs("main", &["mac"], Some("/srv/app"));
        // Spaces and an empty 岗位 field are no change.
        let after = rs(" main ", &["mac", " "], Some("/srv/app "));
        let edit = bot_edit("跑腿", None, Some(&before), " 跑腿 ", " ", Some(&after));
        assert!(edit.is_empty(), "{edit:?}");
        assert!(bot_edit("助手", Some("测试"), None, "助手", "测试", None).is_empty());
    }

    #[test]
    fn an_edit_sends_only_what_changed() {
        let before = rs("main", &["mac"], None);
        let edit = bot_edit(
            "跑腿",
            Some("测试"),
            Some(&before),
            "跑腿二号",
            "测试",
            Some(&before),
        );
        assert_eq!(
            edit,
            BotMemberEdit {
                name: Some("跑腿二号".into()),
                ..Default::default()
            }
        );
        // Emptying the 岗位 clears it.
        let edit = bot_edit(
            "跑腿",
            Some("测试"),
            Some(&before),
            "跑腿",
            "",
            Some(&before),
        );
        assert_eq!(edit.role, Some(None));
        assert_eq!((edit.name, edit.runner), (None, None));
        // A new label replaces the runner, cleaned.
        let after = rs("main", &["mac", " office "], None);
        let edit = bot_edit("跑腿", None, Some(&before), "跑腿", "", Some(&after));
        assert_eq!(
            edit.runner,
            Some(RunnerChange::Set(rs("main", &["mac", "office"], None)))
        );
    }

    #[test]
    fn switching_the_runner_sets_or_removes_it() {
        let runner = rs("main", &[], None);
        let on = bot_edit("助手", None, None, "助手", "", Some(&runner));
        assert_eq!(on.runner, Some(RunnerChange::Set(runner.clone())));
        let off = bot_edit("助手", None, Some(&runner), "助手", "", None);
        assert_eq!(off.runner, Some(RunnerChange::Remove));
    }
}

#[cfg(test)]
mod once_only_step_tests {
    use std::sync::Arc;

    use gpui::TestAppContext;

    use super::*;
    use crate::{data::ChatProvider, fake::FakeProvider};

    struct Host;

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// The step that shows an invite code once: Esc does not throw it away,
    /// and Return is 完成, its default button.
    #[gpui::test]
    fn escape_keeps_the_created_step_and_return_closes_it(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn ChatProvider> = FakeProvider::new();
        let services = cx.update(|cx| Services::new(provider, cx));
        let (_, cx) = cx.add_window_view(|window, cx| {
            let host = cx.new(|_| Host);
            gpui_component::Root::new(host, window, cx)
        });
        let form = cx.update(|window, cx| open_invite(services, window, cx));
        cx.run_until_parked();

        // While the form is being filled, Esc still closes the sheet.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));

        let services = form.read_with(cx, |f, _| f.services.clone());
        let form = cx.update(|window, cx| open_invite(services, window, cx));
        cx.run_until_parked();
        form.update_in(cx, |f, window, cx| {
            f.fill("新同事", window, cx);
            f.fill_role("设计", window, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(
            form.read_with(cx, |f, _| f.created.is_some()),
            "the code is shown"
        );

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
