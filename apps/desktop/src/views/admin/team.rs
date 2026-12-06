//! 团队管理 › 成员: every member in a table (成员 and 岗位, 级别, this week's 话题, 本周花费 with a
//! budget bar for AI members, 最近) with tabs 全部 / 人 / AI 成员 / 邀请中 / 已停用 and headers that
//! sort, and an inspector for the selected member: this week's numbers, recent 话题, the AI members
//! they use most, 级别, when they joined and who invited them, and their devices.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, relative,
};
use gpui_component::input::InputState;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

use chat_core::proto::{TeamRoster, TeamUsage};

use super::{AdminView, model};
use crate::{
    copy::{admin as m, fill},
    data::{Member, MemberKind, TeamRole},
    ui::{
        MemberAvatar, Sym,
        icons::sym as sym_icon,
        native::{
            Alert, AlertTone, Badge, FocusRow as _, NativeType as _, PushSize, PushStyle,
            SearchField, Segment, Segmented, StatusBadge, TruncText, native_colors,
            panel_card_surface, progress, push_button,
            tokens::{avatar, height, monitor as t, radius, space},
        },
        sf_symbols::SymSize,
    },
    views::settings::widgets::answer,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TeamTab {
    #[default]
    All,
    People,
    Ai,
    Invited,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamSortKey {
    Name,
    Level,
    Topics,
    Spend,
    Recent,
}

pub struct Team {
    pub roster: Option<TeamRoster>,
    pub week: Option<TeamUsage>,
    /// The team's AI 服务 is set up; `None` until read.
    pub ai_configured: Option<bool>,
    pub error: Option<String>,
    pub tab: TeamTab,
    pub sort: (TeamSortKey, bool),
    pub selected: Option<String>,
    /// Why the last 「设为…」 did not go through.
    pub role_error: Option<String>,
    /// Why the last 停用 or 重新启用 did not go through: the alert's title and the reason.
    pub action_error: Option<(String, String)>,
    /// The 「设为…」 that failed (who, which 身份), for its alert's 重试.
    pub role_retry: Option<(String, TeamRole)>,
    /// The 停用 (`true`) or 重新启用 that failed and for whom, for its alert's 重试.
    pub action_retry: Option<(String, bool)>,
    search: Option<Entity<InputState>>,
}

impl Default for Team {
    fn default() -> Self {
        Self {
            roster: None,
            week: None,
            ai_configured: None,
            error: None,
            tab: TeamTab::default(),
            sort: (TeamSortKey::Spend, true),
            selected: None,
            role_error: None,
            action_error: None,
            role_retry: None,
            action_retry: None,
            search: None,
        }
    }
}

impl Team {
    pub(super) fn ensure_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<AdminView>,
    ) -> Option<gpui::Subscription> {
        if self.search.is_some() {
            return None;
        }
        let s = cx.new(|cx| InputState::new(window, cx).placeholder(m::TEAM_SEARCH));
        let sub = cx.subscribe(&s, |_, _, e: &gpui_component::input::InputEvent, cx| {
            if matches!(e, gpui_component::input::InputEvent::Change) {
                cx.notify();
            }
        });
        self.search = Some(s);
        Some(sub)
    }

    #[cfg(test)]
    pub(super) fn has_input(&self) -> bool {
        self.search.is_some()
    }
}

/// One row of the table.
#[derive(Clone, Debug)]
pub struct Row {
    pub member: Member,
    /// 身份 (所有者, 管理员, 普通成员).
    pub role: TeamRole,
    pub topics: u32,
    pub spend: f64,
    pub budget_cents: Option<u64>,
    /// When last seen (people) or 0; AI members use `ai_state`.
    pub seen: Option<u64>,
    pub ai_state: Option<&'static str>,
}

/// The rows in sort order; ties keep the name order.
pub fn sort_rows(mut rows: Vec<Row>, key: TeamSortKey, desc: bool) -> Vec<Row> {
    rows.sort_by_cached_key(|r| r.member.name.to_lowercase());
    let level = |r: &Row| match r.role {
        TeamRole::Owner => 2.,
        TeamRole::Admin => 1.,
        TeamRole::Member => 0.,
    };
    let val = |r: &Row| -> f64 {
        match key {
            TeamSortKey::Name => 0.,
            TeamSortKey::Level => level(r),
            TeamSortKey::Topics => r.topics as f64,
            TeamSortKey::Spend => r.spend,
            TeamSortKey::Recent => {
                r.seen.unwrap_or(0) as f64 + if r.ai_state.is_some() { 1e15 } else { 0. }
            }
        }
    };
    if key == TeamSortKey::Name {
        if desc {
            rows.reverse();
        }
    } else {
        rows.sort_by(|a, b| {
            let o = val(a).total_cmp(&val(b));
            if desc { o.reverse() } else { o }
        });
    }
    rows
}

impl AdminView {
    pub(super) fn fetch_team(&mut self, cx: &mut Context<Self>) {
        let roster = self.services.provider.team_roster();
        let (from, to) = super::usage::UsageRange::Week.span(crate::selftest::clock::local_now());
        let week = self.services.provider.team_usage(from, to);
        let ai = self.services.provider.ai_service();
        if self.fleet.monitors.is_empty() {
            self.fetch_fleet(cx);
        }
        cx.spawn(async move |this, cx| {
            let (r, w) = (answer(roster).await, answer(week).await);
            let ai = answer(ai).await;
            let _ = this.update(cx, |this, cx| {
                if let Ok(ai) = ai {
                    this.team.ai_configured = Some(ai.provider.is_some());
                }
                match r {
                    Ok(r) => {
                        this.team.roster = Some(r);
                        this.team.error = None;
                    }
                    Err(e) => {
                        this.team.error =
                            Some(crate::views::settings::widgets::error_text(e).to_string())
                    }
                }
                if let Ok(w) = w {
                    this.team.week = Some(w);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 在做 / 等你 / 空闲 of an AI member, from the machines' runs.
    fn ai_state(&self, id: &str) -> &'static str {
        let (mut running, mut waiting) = (0, 0);
        for d in self.fleet.monitors.values() {
            for mm in d.members.iter().filter(|x| x.member_id == id) {
                running += mm.running;
                waiting += mm.waiting;
            }
        }
        if waiting > 0 {
            m::TEAM_WAITING
        } else if running > 0 {
            m::TEAM_WORKING
        } else {
            m::TEAM_IDLE
        }
    }

    fn team_rows(&self, cx: &Context<Self>) -> Vec<Row> {
        let week = self.team.week.as_ref();
        let query = self
            .team
            .search
            .as_ref()
            .map(|s| s.read(cx).value().trim().to_lowercase())
            .unwrap_or_default();
        let all = &self.sidebar_snap.members;
        all.iter()
            // A deleted AI member is gone from the team, also from 已停用.
            .filter(|x| x.is_listed())
            .filter(|x| match self.team.tab {
                TeamTab::All => !x.deactivated,
                TeamTab::People => !x.deactivated && x.kind == MemberKind::Human,
                TeamTab::Ai => !x.deactivated && x.kind == MemberKind::Bot,
                TeamTab::Off => x.deactivated,
                TeamTab::Invited => false,
            })
            .filter(|x| {
                query.is_empty()
                    || x.name.to_lowercase().contains(&query)
                    || x.role
                        .as_deref()
                        .is_some_and(|r| r.to_lowercase().contains(&query))
            })
            .cloned()
            .map(|x| {
                let id = x.id.to_string();
                let bot = x.kind == MemberKind::Bot;
                let (topics, spend, budget) = if bot {
                    week.and_then(|w| w.bots.iter().find(|b| b.member_id == id))
                        .map(|b| (b.spend.topics, b.spend.cost_usd, b.budget_cents))
                        .unwrap_or((0, 0., None))
                } else {
                    week.and_then(|w| w.initiators.iter().find(|b| b.member_id == id))
                        .map(|b| (b.spend.topics, b.spend.cost_usd, None))
                        .unwrap_or((0, 0., None))
                };
                let seen = if x.online {
                    Some(now_ms())
                } else {
                    self.team
                        .roster
                        .as_ref()
                        .and_then(|r| r.members.iter().find(|r| r.member_id == id))
                        .and_then(|r| r.last_seen_at)
                };
                Row {
                    ai_state: bot.then(|| self.ai_state(&id)),
                    role: TeamRole::of(&x, all),
                    member: x,
                    topics,
                    spend,
                    budget_cents: budget,
                    seen,
                }
            })
            .collect()
    }

    pub(super) fn team_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let (s1, s2) = (self.services.clone(), self.services.clone());
        div()
            .flex()
            .gap(space::S8)
            .child(
                push_button(
                    "team-add-ai",
                    m::TEAM_ADD_AI,
                    PushStyle::Outline,
                    PushSize::Regular,
                    cx,
                )
                .on_click(move |_, window, cx| {
                    crate::views::settings::open_add_bot(s1.clone(), window, cx);
                }),
            )
            .child(
                push_button(
                    "team-invite",
                    m::TEAM_INVITE,
                    PushStyle::Default,
                    PushSize::Regular,
                    cx,
                )
                .on_click(move |_, window, cx| {
                    crate::views::settings::open_invite(s2.clone(), window, cx);
                }),
            )
            .into_any_element()
    }

    pub(super) fn team_subtitle(&self) -> String {
        let n = self.sidebar_snap.active_members as usize;
        match self
            .team
            .roster
            .as_ref()
            .map(|r| r.invites.len())
            .filter(|i| *i > 0)
        {
            Some(i) => fill(m::TEAM_SUB, &[("n", &n.to_string()), ("i", &i.to_string())]),
            None => fill(m::TEAM_SUB_NO_INVITES, &[("n", &n.to_string())]),
        }
    }

    /// The close button of a failed action's alert: for someone who will not try it again.
    fn dismiss_action(
        id: &'static str,
        run: impl Fn(&mut Self) + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui_component::button::Button {
        let view = cx.entity();
        crate::ui::native::icon_button(
            id,
            Sym::Close,
            crate::copy::common::CLOSE,
            crate::ui::native::IconSize::Small,
            window,
            cx,
        )
        .on_click(move |_, _, cx| {
            view.update(cx, |v, cx| {
                run(v);
                cx.notify();
            })
        })
    }

    pub(super) fn team_page(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let members = &self.sidebar_snap.members;
        let count = |f: &dyn Fn(&Member) -> bool| {
            members.iter().filter(|x| x.is_listed() && f(x)).count() as u32
        };
        let invited = self
            .team
            .roster
            .as_ref()
            .map(|r| r.invites.len() as u32)
            .unwrap_or(0);
        let tabs = [
            (TeamTab::All, m::TEAM_TAB_ALL, count(&|x| !x.deactivated)),
            (
                TeamTab::People,
                m::TEAM_TAB_PEOPLE,
                count(&|x| !x.deactivated && x.kind == MemberKind::Human),
            ),
            (
                TeamTab::Ai,
                m::TEAM_TAB_AI,
                count(&|x| !x.deactivated && x.kind == MemberKind::Bot),
            ),
            (TeamTab::Invited, m::TEAM_TAB_INVITED, invited),
            (TeamTab::Off, m::TEAM_TAB_OFF, count(&|x| x.deactivated)),
        ];
        let view = cx.entity();
        let seg = Segmented::new(
            "team-tabs",
            tabs.iter()
                .map(|(_, l, n)| Segment::Counted((*l).into(), *n)),
        )
        .selected(tabs.iter().position(|t| t.0 == self.team.tab).unwrap_or(0))
        .on_change(move |ix, _, cx| {
            view.update(cx, |v, cx| {
                v.team.tab = tabs[ix.min(4)].0;
                cx.notify();
            })
        });
        let table = if self.team.tab == TeamTab::Invited {
            self.invites_table(cx)
        } else {
            self.members_table(window, cx)
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(space::S16)
            .children(self.team.error.clone().map(|e| {
                Alert::new(Sym::Failed, m::TEAM_FAILED)
                    .on_surface()
                    .tone(AlertTone::Destructive)
                    .description(e)
                    .action(Self::retry_action(
                        "team-retry",
                        |v, cx| {
                            v.team.error = None;
                            v.fetch_team(cx);
                        },
                        cx,
                    ))
                    .action(Self::dismiss_action(
                        "team-dismiss",
                        |v| {
                            v.team.error = None;
                        },
                        window,
                        cx,
                    ))
            }))
            .children(self.team.role_error.clone().map(|e| {
                Alert::new(Sym::Failed, m::TEAM_ROLE_FAILED)
                    .on_surface()
                    .tone(AlertTone::Destructive)
                    .description(e)
                    // The same call again; the alert leaves while it runs.
                    .action(Self::retry_action(
                        "team-role-retry",
                        |v, cx| {
                            v.team.role_error = None;
                            if let Some((id, role)) = v.team.role_retry.take() {
                                let view = cx.entity();
                                set_role(&v.services, &id, role, &view, cx);
                            }
                        },
                        cx,
                    ))
                    .action(Self::dismiss_action(
                        "team-role-dismiss",
                        |v| {
                            v.team.role_error = None;
                            v.team.role_retry = None;
                        },
                        window,
                        cx,
                    ))
            }))
            .children(self.team.action_error.clone().map(|(title, e)| {
                Alert::new(Sym::Failed, title)
                    .on_surface()
                    .tone(AlertTone::Destructive)
                    .description(e)
                    .action(Self::retry_action(
                        "team-action-retry",
                        |v, cx| {
                            v.team.action_error = None;
                            if let Some((id, off)) = v.team.action_retry.take() {
                                let view = cx.entity();
                                set_deactivated(&v.services, &id, off, &view, cx);
                            }
                        },
                        cx,
                    ))
                    .action(Self::dismiss_action(
                        "team-action-dismiss",
                        |v| {
                            v.team.action_error = None;
                            v.team.action_retry = None;
                        },
                        window,
                        cx,
                    ))
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .child(seg)
                    .child(div().flex_1())
                    .children(
                        self.team
                            .search
                            .as_ref()
                            .map(|s| SearchField::new("team-search", s).width(t::MEMBER_INSPECTOR)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(space::S16)
                    .child(div().flex_1().min_w(gpui::Pixels::ZERO).child(table))
                    .child(
                        div()
                            .w(t::MEMBER_INSPECTOR)
                            .flex_none()
                            .child(self.member_inspector(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn members_table(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let k = native_colors(cx);
        let (key, desc) = self.team.sort;
        let rows = sort_rows(self.team_rows(cx), key, desc);
        // One person alone sees no 身份 (design-roles 3.10).
        let solo = self.sidebar_snap.solo;
        let cols: [(TeamSortKey, &'static str, Option<gpui::Pixels>, bool); 5] = [
            (TeamSortKey::Name, m::TEAM_COL_MEMBER, None, false),
            (
                TeamSortKey::Level,
                m::TEAM_COL_LEVEL,
                Some(t::TEAM_COL_LEVEL),
                false,
            ),
            (
                TeamSortKey::Topics,
                m::TEAM_COL_TOPICS,
                Some(t::TEAM_COL_TOPICS),
                true,
            ),
            (
                TeamSortKey::Spend,
                m::TEAM_COL_SPEND,
                Some(t::TEAM_COL_SPEND),
                true,
            ),
            (
                TeamSortKey::Recent,
                m::TEAM_COL_RECENT,
                Some(t::TEAM_COL_RECENT),
                false,
            ),
        ];
        let cell = |w: Option<gpui::Pixels>, right: bool| {
            let c = div()
                .px(t::TEAM_CELL_PAD)
                .flex()
                .items_center()
                .overflow_hidden();
            let c = match w {
                Some(w) => c.w(w).flex_none(),
                None => c.flex_1().min_w(gpui::Pixels::ZERO),
            };
            if right { c.justify_end() } else { c }
        };
        let head = div()
            .h(height::TABLE_HEAD)
            .px(space::S4)
            .flex()
            .items_center()
            .bg(k.group)
            .border_b_1()
            .border_color(k.separator)
            .children(
                cols.iter()
                    .filter(|c| !(solo && c.0 == TeamSortKey::Level))
                    .map(|(sk, label, w, right)| {
                        let on = key == *sk;
                        let sk = *sk;
                        let view = cx.entity();
                        let arrow = if on {
                            if desc { Sym::ArrowDown } else { Sym::ArrowUp }
                        } else {
                            Sym::Sort
                        };
                        // 本周花费 ends on the amounts, before the slot their budgets keep.
                        let cell = cell(*w, *right).when(sk == TeamSortKey::Spend, |d| {
                            d.pr(t::TEAM_CELL_PAD + t::TEAM_SPEND_BUDGET + space::S4)
                        });
                        cell.child(
                            div()
                                .id(SharedString::from(format!("team-sort-{sk:?}")))
                                .flex()
                                .items_center()
                                .gap(space::S4)
                                // The hover fill reaches 4 past the label on both sides;
                                // the ink itself stays on the column's edge.
                                .px(space::S4)
                                .mx(-space::S4)
                                .rounded(radius::ITEM)
                                .hover(|s| s.bg(k.fill_hover))
                                .n_section()
                                .text_color(if on { k.label } else { k.secondary })
                                .on_click(move |_, _, cx| {
                                    view.update(cx, |v, cx| {
                                        let (cur, d) = v.team.sort;
                                        v.team.sort = if cur == sk {
                                            (sk, !d)
                                        } else {
                                            (sk, sk != TeamSortKey::Name)
                                        };
                                        cx.notify();
                                    })
                                })
                                .child(*label)
                                .child(sym_icon(
                                    arrow,
                                    SymSize::INLINE_SMALL,
                                    if on { k.label } else { k.tertiary },
                                )),
                        )
                    }),
            )
            .child(div().w(height::LG).flex_none());
        let n = rows.len();
        let now = now_ms();
        let body: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let id = r.member.id.to_string();
                let selected = self.team.selected.as_deref() == Some(id.as_str());
                let bot = r.member.kind == MemberKind::Bot;
                let sub = match (bot, r.member.role.as_deref()) {
                    (true, Some(role)) => fill(m::TEAM_AI_ROLE, &[("role", role)]),
                    (true, None) => m::TEAM_AI.to_string(),
                    (false, role) => role.unwrap_or_default().to_string(),
                };
                // Usable: whose AI member it is (design-personal-ai 3.5).
                let me = crate::views::settings::my_id(&self.services);
                let sub = match crate::views::settings::members::whose_bot(
                    &r.member,
                    me.as_deref(),
                    false,
                    |id| {
                        self.services
                            .provider
                            .member(id)
                            .map(|p| crate::ui::avatar::name_beside_avatar(&p.name).to_string())
                    },
                ) {
                    Some(whose) => format!("{whose} · {sub}"),
                    None => sub,
                };
                let level = role_word(r.role);
                // A state is a StatusBadge (icon + word, §2.12), never a colored text run.
                // 空闲 and 离线 wear the outline dot; how long is in the tooltip, the column
                // has no room for it.
                let badge = |state, word: &'static str| {
                    StatusBadge::new(state, word)
                        .dense()
                        // The selected row's fill would swallow the badge's own.
                        .on_fill(selected)
                        .into_any_element()
                };
                let recent: AnyElement = if r.member.deactivated {
                    badge(crate::ui::native::BadgeState::Deactivated, m::TEAM_OFF)
                } else if r.ai_state == Some(m::TEAM_WAITING) {
                    badge(crate::ui::native::BadgeState::NeedsYou, m::TEAM_WAITING)
                } else if r.ai_state == Some(m::TEAM_WORKING) {
                    badge(crate::ui::native::BadgeState::Working, m::TEAM_WORKING)
                } else if let Some(s) = r.ai_state {
                    badge(crate::ui::native::BadgeState::Offline, s)
                } else if r.member.online {
                    badge(crate::ui::native::BadgeState::Online, m::TEAM_ONLINE_NOW)
                } else {
                    match r.seen {
                        Some(t) => {
                            // The state is the badge; how long is in its tooltip, whole minutes
                            // at the finest.
                            let minutes = (now.saturating_sub(t) / 60_000).max(1);
                            let d = model::duration(minutes * 60_000);
                            let tip: SharedString = fill(m::FLEET_OFFLINE_FOR, &[("d", &d)]).into();
                            div()
                                .id(SharedString::from(format!("team-seen-{id}")))
                                .tooltip(move |window, cx| {
                                    gpui_component::tooltip::Tooltip::new(tip.clone())
                                        .build(window, cx)
                                })
                                .child(badge(
                                    crate::ui::native::BadgeState::Offline,
                                    m::MACHINE_OFFLINE,
                                ))
                                .into_any_element()
                        }
                        // 从没上线 only once the roster said so: unread, nothing is known.
                        None if self.team.roster.is_some() => m::TEAM_NEVER.into_any_element(),
                        None => "—".into_any_element(),
                    }
                };
                let budget = r.budget_cents.filter(|b| *b > 0).map(|b| {
                    fill(
                        m::TEAM_SPEND_BUDGET,
                        &[("budget", &format!("${}", b / 100))],
                    )
                });
                // The bar means one thing: spend against the budget. No budget, no bar.
                let share = r
                    .budget_cents
                    .filter(|b| *b > 0)
                    .map(|b| (r.spend / (b as f64 / 100.)) as f32);
                let over = share.is_some_and(|s| s > 1.);
                let more = self.member_menu(&r.member, r.role, window, cx);
                let view = cx.entity();
                let sel_id = id.clone();
                div()
                    .id(SharedString::from(format!("team-row-{id}")))
                    .min_h(height::TABLE_ROW)
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .n_body()
                    .n_figures()
                    .when(selected, |d| d.bg(k.selection))
                    .when(i + 1 < n, |d| d.border_b_1().border_color(k.separator))
                    // Hover, a tab stop, the arrow keys, Enter and Space (§2.7).
                    .focus_row(selected, cx)
                    .framed_ring(cx)
                    .on_click(move |_, _, cx| {
                        let id = sel_id.clone();
                        view.update(cx, |v, cx| {
                            v.team.selected = Some(id);
                            cx.notify();
                        })
                    })
                    .child(
                        cell(None, false)
                            .gap(space::S12)
                            .child(MemberAvatar::new(Some(&r.member), avatar::SM))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(gpui::Pixels::ZERO)
                                    .flex()
                                    .flex_col()
                                    .child(TruncText::new(r.member.name.clone()).n_headline())
                                    .when(!sub.is_empty(), |d| {
                                        d.child(
                                            TruncText::new(sub)
                                                .n_footnote()
                                                .text_color(k.secondary),
                                        )
                                    }),
                            ),
                    )
                    .when(!solo, |d| {
                        d.child(cell(Some(t::TEAM_COL_LEVEL), false).child(Badge::new(level)))
                    })
                    .child(cell(Some(t::TEAM_COL_TOPICS), true).child(r.topics.to_string()))
                    .child(
                        cell(Some(t::TEAM_COL_SPEND), true).child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(space::S4)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_end()
                                        .gap(space::S4)
                                        // Over the budget: a word and an icon, before the
                                        // amount so every amount ends at one x (§1.3, F1).
                                        .when(over, |d| {
                                            d.child(
                                                StatusBadge::new(
                                                    crate::ui::native::BadgeState::NeedsYou,
                                                    m::TEAM_OVER_BUDGET,
                                                )
                                                .dense()
                                                .on_fill(selected),
                                            )
                                        })
                                        .child(div().n_headline().child(usd(r.spend)))
                                        .child(
                                            div()
                                                .flex_none()
                                                .min_w(t::TEAM_SPEND_BUDGET)
                                                .text_right()
                                                .whitespace_nowrap()
                                                .n_footnote()
                                                .text_color(k.secondary)
                                                .children(budget),
                                        ),
                                )
                                .children(share.map(|s| progress(s, cx))),
                        ),
                    )
                    .child(
                        // The ⋯ column beside it keeps the gap: the words get the padding.
                        cell(Some(t::TEAM_COL_RECENT), false)
                            .pr(gpui::Pixels::ZERO)
                            .text_color(k.secondary)
                            .child(recent),
                    )
                    .child(
                        div()
                            .w(height::LG)
                            .flex_none()
                            .flex()
                            .justify_center()
                            .child(more),
                    )
                    .into_any_element()
            })
            .collect();
        div()
            .rounded(radius::CONTAINER)
            .border_1()
            .border_color(k.separator)
            .bg(k.admin_panel())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(head)
            .when(body.is_empty(), |d| {
                d.child(
                    div()
                        .h(height::TABLE_ROW * 2.)
                        .flex()
                        .items_center()
                        .justify_center()
                        .n_body()
                        .text_color(k.secondary)
                        .child(m::TEAM_EMPTY),
                )
            })
            .children(body)
            .into_any_element()
    }

    fn member_menu(
        &self,
        x: &Member,
        role: TeamRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let services = self.services.clone();
        let id = x.id.to_string();
        let off = x.deactivated;
        // Only a deactivated AI member can be deleted (the server asks the same).
        let deletable = off && x.is_bot();
        let name = x.name.clone();
        let view = cx.entity();
        // 「设为…」 (the 所有者 only) and 停用 (a 管理员 or 所有者 target needs the 所有者).
        let team_owner = crate::views::settings::i_am_team_owner(&self.services);
        let me = self.services.me();
        let offer = crate::views::settings::roles_to_offer(x, role, me.as_deref(), team_owner);
        // Nobody stops themselves from here, as nobody changes their own 身份.
        let may_stop = crate::views::settings::may_deactivate(role, team_owner)
            && me.as_deref() != Some(x.id.as_str());
        if !crate::views::settings::has_member_menu(x, &offer, may_stop) {
            return div().into_any_element();
        }
        // The roster's member, for the AI member sheets.
        let member = x.is_bot().then(|| x.clone());
        crate::views::settings::widgets::more_button(
            SharedString::from(format!("team-more-{id}")),
            window,
            cx,
        )
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
            let (services, id, view) = (services.clone(), id.clone(), view.clone());
            // An AI member: 更换电脑… (常用设置) and 编辑… (everything). Without them 团队管理
            // had no way to change an AI member's computer.
            let bot_items = member.is_some() && !off;
            let menu = match member.clone().filter(|_| !off) {
                Some(bot) => {
                    let (s1, b1) = (services.clone(), bot.clone());
                    let (s2, b2) = (services.clone(), bot);
                    menu.item(
                        PopupMenuItem::new(crate::copy::settings::QUICK_MENU).on_click(
                            move |_, window, cx| {
                                crate::views::settings::bot_quick::open_bot_quick(
                                    s1.clone(),
                                    &b1,
                                    window,
                                    cx,
                                )
                            },
                        ),
                    )
                    .item(
                        PopupMenuItem::new(crate::copy::native_kit::EDIT).on_click(
                            move |_, window, cx| {
                                crate::views::settings::members::open_edit_bot(
                                    s2.clone(),
                                    &b2,
                                    window,
                                    cx,
                                );
                            },
                        ),
                    )
                }
                None => menu,
            };
            let menu = if bot_items && !offer.is_empty() {
                menu.separator()
            } else {
                menu
            };
            let menu = offer.iter().fold(menu, |menu, &role| {
                let (services, id, view, name) =
                    (services.clone(), id.clone(), view.clone(), name.clone());
                menu.item(
                    PopupMenuItem::new(crate::views::settings::set_role_text(role)).on_click(
                        move |_, window, cx| {
                            let (services, id, view) = (services.clone(), id.clone(), view.clone());
                            crate::views::settings::ask_before_role(
                                role,
                                &name,
                                move |_, cx| set_role(&services, &id, role, &view, cx),
                                window,
                                cx,
                            );
                        },
                    ),
                )
            });
            if !may_stop {
                return menu;
            }
            let menu = if offer.is_empty() && !bot_items {
                menu
            } else {
                menu.separator()
            };
            let (s2, id2, view2) = (services.clone(), id.clone(), view.clone());
            let menu = menu.item(
                PopupMenuItem::new(if off {
                    m::TEAM_REACTIVATE
                } else {
                    m::TEAM_DEACTIVATE
                })
                .on_click({
                    let name = name.clone();
                    move |_, window, cx| {
                        // 重新启用 undoes itself; 停用… asks first (the "…" promises it).
                        if off {
                            set_deactivated(&services, &id, false, &view, cx);
                        } else {
                            confirm_deactivate(
                                services.clone(),
                                id.clone(),
                                &name,
                                view.clone(),
                                window,
                                cx,
                            );
                        }
                    }
                }),
            );
            // hide-delete/1: a deactivated AI member can leave the team for good.
            if !(deletable && s2.provider.can_hide_delete()) {
                return menu;
            }
            let name = name.clone();
            menu.item(
                PopupMenuItem::element(|_: &mut Window, cx: &mut gpui::App| {
                    div()
                        .text_color(native_colors(cx).red)
                        .child(m::TEAM_DELETE)
                })
                .on_click(move |_, window, cx| {
                    confirm_delete_member(s2.clone(), id2.clone(), &name, view2.clone(), window, cx)
                }),
            )
        })
        .into_any_element()
    }

    fn invites_table(&self, cx: &mut Context<Self>) -> AnyElement {
        let k = native_colors(cx);
        let invites = self
            .team
            .roster
            .as_ref()
            .map(|r| r.invites.clone())
            .unwrap_or_default();
        let now = now_ms();
        let n = invites.len();
        div()
            .rounded(radius::CONTAINER)
            .border_1()
            .border_color(k.separator)
            .bg(k.admin_panel())
            .overflow_hidden()
            .flex()
            .flex_col()
            .when(n == 0, |d| {
                d.child(
                    div()
                        .h(height::TABLE_ROW * 2.)
                        .flex()
                        .items_center()
                        .justify_center()
                        .n_body()
                        .text_color(k.secondary)
                        .child(m::TEAM_NO_INVITES),
                )
            })
            .children(invites.into_iter().enumerate().map(|(i, inv)| {
                let level = if inv.level == "owner" {
                    m::LEVEL_OWNER
                } else {
                    m::LEVEL_MEMBER
                };
                div()
                    .min_h(height::TABLE_ROW)
                    .px(space::S16)
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .n_body()
                    .when(i + 1 < n, |d| d.border_b_1().border_color(k.separator))
                    .child(
                        div()
                            .flex_1()
                            .min_w(gpui::Pixels::ZERO)
                            .flex()
                            .flex_col()
                            .child(TruncText::new(inv.name.clone()).n_headline())
                            .children(
                                inv.role.clone().map(|r| {
                                    TruncText::new(r).n_footnote().text_color(k.secondary)
                                }),
                            ),
                    )
                    .child(Badge::new(level))
                    .child(
                        div()
                            .w(t::COL_TOKENS)
                            .text_color(k.secondary)
                            .child(self.member_name(&inv.created_by)),
                    )
                    .child(
                        div()
                            .w(t::COL_CPU)
                            .text_right()
                            .n_figures()
                            .text_color(k.secondary)
                            .child(fill(
                                m::TEAM_EXPIRES_IN,
                                &[("d", &model::duration(inv.expires_at.saturating_sub(now)))],
                            )),
                    )
            }))
            .into_any_element()
    }

    fn member_inspector(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let _ = window;
        let k = native_colors(cx);
        let Some(id) = self.team.selected.clone() else {
            // The compact Empty (§2.13): an icon and the line, never a lone line.
            return panel_card_surface(cx)
                .p(space::S24)
                .child(crate::ui::native::EmptyLine::new(m::TEAM_PICK).icon(Sym::Members))
                .into_any_element();
        };
        let Some(x) = self.services.provider.member(&id) else {
            return div().into_any_element();
        };
        let bot = x.kind == MemberKind::Bot;
        let row = self
            .team_rows(cx)
            .into_iter()
            .find(|r| r.member.id.as_str() == id);
        let (topics, spend) = row.as_ref().map(|r| (r.topics, r.spend)).unwrap_or((0, 0.));
        // The week the other two tiles count: from Monday.
        let (week_from, week_to) =
            super::usage::UsageRange::Week.span(crate::selftest::clock::local_now());
        let artifacts = self
            .services
            .provider
            .all_artifacts()
            .iter()
            .filter(|(_, a)| {
                a.created_by.as_str() == id
                    && (week_from..week_to).contains(&(a.updated_at.max(0) as u64))
            })
            .count();
        // Recent 话题: the ones they asked for or worked on, newest first.
        let mut recent: Vec<(String, String, crate::ui::native::BadgeState, String, u64)> = vec![];
        let mut uses: Vec<(String, u32)> = vec![];
        let me = match self.services.provider.session() {
            crate::data::SessionState::SignedIn { me, .. } => Some(me.id.to_string()),
            _ => None,
        };
        for g in self.services.provider.groups() {
            for tp in self.services.provider.topics(&g.id) {
                let runs = self.services.provider.runs(&g.id, &tp.id);
                let mine = tp.created_by.as_str() == id
                    || runs.iter().any(|r| {
                        r.bot_id.as_str() == id || r.requested_by.as_deref() == Some(id.as_str())
                    });
                for r in runs
                    .iter()
                    .filter(|r| r.requested_by.as_deref() == Some(id.as_str()))
                {
                    match uses.iter_mut().find(|u| u.0 == r.bot_id.as_str()) {
                        Some(u) => u.1 += 1,
                        None => uses.push((r.bot_id.to_string(), 1)),
                    }
                }
                if mine {
                    let state = crate::views::topic_page::topic_state(
                        self.services.provider.as_ref(),
                        me.as_deref(),
                        &tp,
                    );
                    recent.push((
                        tp.title.clone(),
                        state.short.clone(),
                        state.badge,
                        state.text.clone(),
                        tp.last_activity_at as u64,
                    ));
                }
            }
        }
        recent.sort_by_key(|a| std::cmp::Reverse(a.4));
        uses.sort_by_key(|a| std::cmp::Reverse(a.1));
        // With the server's split of 用量 by person and AI member, count this week's 话题 there:
        // whom a person asks most, or who asks an AI member most.
        let pairs = self
            .team
            .week
            .as_ref()
            .map(|w| w.pairs.as_slice())
            .filter(|p| !p.is_empty());
        let by_topics = pairs.is_some();
        if let Some(pairs) = pairs {
            uses = pairs
                .iter()
                .filter_map(|x| {
                    let other = if bot {
                        (x.member_id == id).then(|| x.initiator_id.clone())
                    } else {
                        (x.initiator_id == id).then(|| x.member_id.clone())
                    };
                    other.map(|o| (o, x.spend.topics))
                })
                .filter(|u| u.1 > 0)
                .collect();
            uses.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        }
        let max_use = uses.first().map(|u| u.1).unwrap_or(1).max(1);
        let roster = self
            .team
            .roster
            .as_ref()
            .and_then(|r| r.members.iter().find(|r| r.member_id == id));
        let joined = roster.map(|r| {
            let date = super::clock_day(r.joined_at);
            let date = date.split(' ').take(4).collect::<Vec<_>>().join(" ");
            match r.added_by.as_deref() {
                Some(by) => fill(
                    m::TEAM_JOINED_BY,
                    &[("date", &date), ("who", &self.member_name(by))],
                ),
                None => date,
            }
        });
        let all = &self.sidebar_snap.members;
        let role = TeamRole::of(&x, all);
        let solo = self.sidebar_snap.solo;
        let level_word = role_word(role);
        let offer = crate::views::settings::roles_to_offer(
            &x,
            role,
            self.sidebar_snap.me.as_ref().map(|m| m.id.as_str()),
            self.sidebar_snap.role == Some(TeamRole::Owner),
        );
        // The 所有者 changes it here too; everyone else reads the word.
        let level: AnyElement = if offer.is_empty() {
            div().child(level_word).into_any_element()
        } else {
            let services = self.services.clone();
            let view = cx.entity();
            let mid = id.clone();
            let name = x.name.clone();
            crate::ui::native::pull_down("team-level", level_word, PushSize::Small, window, cx)
                .dropdown_menu(move |menu, _, _| {
                    offer.iter().fold(menu, |menu, &role| {
                        let (services, id, view, name) =
                            (services.clone(), mid.clone(), view.clone(), name.clone());
                        menu.item(
                            PopupMenuItem::new(crate::views::settings::set_role_text(role))
                                .on_click(move |_, window, cx| {
                                    let (services, id, view) =
                                        (services.clone(), id.clone(), view.clone());
                                    crate::views::settings::ask_before_role(
                                        role,
                                        &name,
                                        move |_, cx| set_role(&services, &id, role, &view, cx),
                                        window,
                                        cx,
                                    );
                                }),
                        )
                    })
                })
                .into_any_element()
        };
        let stat = |v: String, l: &'static str| {
            div()
                .flex_1()
                .min_w(gpui::Pixels::ZERO)
                .px(space::S8)
                .py(space::S12)
                .rounded(radius::CONTAINER)
                .bg(k.group)
                .border_1()
                .border_color(k.separator)
                .flex()
                .flex_col()
                .child(
                    // An amount stays on one line and inside its tile.
                    TruncText::new(v)
                        .n_title3()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .n_figures(),
                )
                .child(div().n_footnote().text_color(k.secondary).child(l))
        };
        let fact = |l: &'static str, v: AnyElement| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(space::S12)
                .n_body()
                .child(div().flex_none().text_color(k.secondary).child(l))
                .child(v)
        };
        let devices: Vec<String> = roster
            .map(|r| {
                r.devices
                    .iter()
                    .take(3)
                    .map(|d| d.label.clone())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        panel_card_surface(cx)
            .p(space::S24)
            .flex()
            .flex_col()
            .gap(space::S16)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .child(MemberAvatar::new(Some(&x), avatar::LG))
                    .child(
                        div()
                            .flex_1()
                            .min_w(gpui::Pixels::ZERO)
                            .flex()
                            .flex_col()
                            .child(
                                TruncText::new(x.name.clone())
                                    .n_title3()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(
                                TruncText::new(
                                    [
                                        x.role.clone().unwrap_or_default(),
                                        if solo {
                                            String::new()
                                        } else {
                                            level_word.to_string()
                                        },
                                    ]
                                    .into_iter()
                                    .filter(|s| !s.is_empty())
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                                )
                                .n_footnote()
                                .text_color(k.secondary),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(space::S8)
                    .child(stat(topics.to_string(), m::TEAM_STAT_TOPICS))
                    .child(stat(artifacts.to_string(), m::TEAM_STAT_ARTIFACTS))
                    .child(stat(usd(spend), m::TEAM_STAT_SPEND)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .child(
                        div()
                            .n_section()
                            .text_color(k.secondary)
                            .child(m::TEAM_RECENT_TOPICS),
                    )
                    .when(recent.is_empty(), |d| {
                        d.child(
                            div()
                                .n_body()
                                .text_color(k.secondary)
                                .child(m::TEAM_NO_TOPICS),
                        )
                    })
                    .children(
                        recent
                            .into_iter()
                            .take(4)
                            .map(|(title, short, badge, text, _)| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(space::S8)
                                    .child(sym_icon(Sym::Topic, SymSize::INLINE_SMALL, k.secondary))
                                    .child(TruncText::new(title).flex_1().n_body())
                                    .when(!short.is_empty(), |d| {
                                        d.child(
                                            StatusBadge::new(
                                                badge,
                                                if short.is_empty() { text } else { short },
                                            )
                                            .dense(),
                                        )
                                    })
                            }),
                    ),
            )
            .when(!uses.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S8)
                        .child(div().n_section().text_color(k.secondary).child(if bot {
                            m::TEAM_ASKED_BY
                        } else {
                            m::TEAM_USES_MOST
                        }))
                        .children(uses.iter().take(3).map(|(bid, n)| {
                            let member = self.services.provider.member(bid);
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .child(MemberAvatar::new(member.as_ref(), avatar::XS))
                                .child(div().w(relative(0.3)).n_body().child(self.member_name(bid)))
                                .child(
                                    div()
                                        .flex_1()
                                        .child(progress(*n as f32 / max_use as f32, cx)),
                                )
                                // A fixed, right-aligned count: the bar is the only part
                                // that flexes, so every bar ends at one x.
                                .child(
                                    div()
                                        .flex_none()
                                        .w(t::TEAM_USE_COUNT)
                                        .text_right()
                                        .n_footnote()
                                        .n_figures()
                                        .text_color(k.secondary)
                                        .child(fill(
                                            if by_topics {
                                                m::HOME_WHO_TOPICS
                                            } else {
                                                m::TEAM_TIMES
                                            },
                                            &[("n", &n.to_string())],
                                        )),
                                )
                        })),
                )
            })
            .child(
                div()
                    .pt(space::S16)
                    .border_t_1()
                    .border_color(k.separator)
                    .flex()
                    .flex_col()
                    .gap(space::S12)
                    .when(!solo, |d| d.child(fact(m::TEAM_LEVEL, level)))
                    .children(
                        joined.map(|j| fact(m::TEAM_JOINED, div().child(j).into_any_element())),
                    )
                    .when(bot, |d| {
                        let models = self
                            .team
                            .week
                            .as_ref()
                            .map(|w| super::usage::model_names(w, &id))
                            .unwrap_or_default();
                        d.child(fact(
                            m::TEAM_MODELS,
                            if models.is_empty() {
                                div()
                                    .text_color(k.secondary)
                                    .child(m::TEAM_NO_MODELS)
                                    .into_any_element()
                            } else {
                                // One a line: names are long ("Claude Sonnet 5.5").
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .children(models.into_iter().map(TruncText::new))
                                    .into_any_element()
                            },
                        ))
                    })
                    .when(!bot, |d| {
                        d.child(fact(
                            m::TEAM_DEVICES,
                            TruncText::new(if devices.is_empty() {
                                m::TEAM_NO_DEVICES.to_string()
                            } else {
                                devices.join("、")
                            })
                            // Cut or short, the value ends on the card's edge like the rows
                            // above it.
                            .flex_1()
                            .text_right()
                            // Nothing to name: quieter than the facts above it.
                            .when(devices.is_empty(), |t| t.text_color(k.secondary))
                            .into_any_element(),
                        ))
                    }),
            )
            .into_any_element()
    }
}

/// The word of a 身份 in 团队管理.
pub fn role_word(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Owner => m::ROLE_OWNER,
        TeamRole::Admin => m::LEVEL_OWNER,
        TeamRole::Member => m::LEVEL_MEMBER,
    }
}

/// Gives `id` a 身份 and reads the team again; a refusal shows on the page.
fn set_role(
    services: &crate::app::Services,
    id: &str,
    role: TeamRole,
    view: &Entity<AdminView>,
    cx: &mut gpui::App,
) {
    let reply = services.provider.set_member_role(id, role);
    let view = view.clone();
    let id = id.to_string();
    cx.spawn(async move |cx| {
        let result = answer(reply).await;
        let _ = view.update(cx, |v, cx| {
            v.team.role_retry = result.is_err().then_some((id, role));
            v.team.role_error = result
                .err()
                .map(|e| crate::views::settings::role_error_text(e).to_string());
            v.fetch_team(cx)
        });
    })
    .detach();
}

/// Deactivates or reactivates `id` and reads the team again; a refusal shows on the page.
fn set_deactivated(
    services: &crate::app::Services,
    id: &str,
    deactivated: bool,
    view: &Entity<AdminView>,
    cx: &mut gpui::App,
) {
    let reply = services.provider.set_member_deactivated(id, deactivated);
    let view = view.clone();
    // The alert outlives the dialog: it names whom 重试 is about.
    let name = services
        .provider
        .member(id)
        .map(|x| x.name)
        .unwrap_or_else(|| m::UNKNOWN_MEMBER.to_string());
    let title = fill(
        if deactivated {
            m::TEAM_DEACTIVATE_FAILED
        } else {
            m::TEAM_REACTIVATE_FAILED
        },
        &[("name", &name)],
    );
    let id = id.to_string();
    cx.spawn(async move |cx| {
        let result = answer(reply).await;
        let _ = view.update(cx, |v, cx| {
            v.team.action_retry = result.is_err().then_some((id, deactivated));
            v.team.action_error = result.err().map(|e| {
                (
                    title,
                    crate::views::settings::widgets::error_text(e).to_string(),
                )
            });
            v.fetch_team(cx)
        });
    })
    .detach();
}

/// Asks before deactivating a member; on 停用 deactivates and reads the team again.
pub(super) fn confirm_deactivate(
    services: crate::app::Services,
    id: String,
    name: &str,
    view: Entity<AdminView>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    use crate::views::nav::dialogs;
    // What stops differs: an AI member's work, a person's way in.
    let body = if services.provider.member(&id).is_some_and(|x| x.is_bot()) {
        m::TEAM_DEACTIVATE_CONFIRM_BODY_AI
    } else {
        m::TEAM_DEACTIVATE_CONFIRM_BODY_PERSON
    };
    dialogs::destructive_alert(
        "deactivate-member",
        m::TEAM_DEACTIVATE_CONFIRM_TITLE.to_string(),
        fill(body, &[("name", name)]),
        m::TEAM_DEACTIVATE_OK,
        move |_, cx| set_deactivated(&services, &id, true, &view, cx),
        window,
        cx,
    );
}

/// Asks before deleting a deactivated AI member for good (the 离开群 alert); on 删除 deletes
/// it and reads the team again. A refusal shows an alert with the reason.
fn confirm_delete_member(
    services: crate::app::Services,
    id: String,
    name: &str,
    view: Entity<AdminView>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    use crate::views::nav::dialogs;
    dialogs::destructive_alert(
        "delete-member",
        m::TEAM_DELETE_CONFIRM_TITLE.to_string(),
        fill(m::TEAM_DELETE_CONFIRM_BODY, &[("name", name)]),
        m::TEAM_DELETE_OK,
        move |window, cx| {
            let reply = services.provider.delete_member(&id);
            let view = view.clone();
            let handle = window.window_handle();
            cx.spawn(async move |cx| {
                let result = answer(reply).await;
                if let Err(e) = result {
                    let _ = handle.update(cx, |_, window, cx| {
                        dialogs::error_alert(
                            m::TEAM_DELETE_FAILED,
                            crate::views::settings::widgets::error_text(e),
                            |_, _| {},
                            window,
                            cx,
                        )
                    });
                }
                view.update(cx, |v, cx| v.fetch_team(cx));
            })
            .detach();
        },
        window,
        cx,
    );
}

fn usd(x: f64) -> String {
    format!("${x:.2}")
}

fn now_ms() -> u64 {
    crate::selftest::clock::local_now()
        .timestamp_millis()
        .max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::MemberLevel;

    fn row(name: &str, spend: f64, topics: u32, owner: bool) -> Row {
        Row {
            member: Member {
                name: name.into(),
                level: if owner {
                    MemberLevel::Owner
                } else {
                    MemberLevel::Member
                },
                id: name.into(),
                kind: MemberKind::Bot,
                role: None,
                avatar_url: None,
                deactivated: false,
                online: false,
                character: None,
                team_owner: false,
                owner_id: None,
                deleted: false,
            },
            role: if owner {
                TeamRole::Admin
            } else {
                TeamRole::Member
            },
            topics,
            spend,
            budget_cents: None,
            seen: None,
            ai_state: None,
        }
    }

    #[test]
    fn headers_sort_and_flip() {
        let rows = vec![
            row("Scout", 61., 38, false),
            row("Forge", 86., 56, true),
            row("Ledger", 32., 21, false),
        ];
        let names = |r: Vec<Row>| r.into_iter().map(|r| r.member.name).collect::<Vec<_>>();
        assert_eq!(
            names(sort_rows(rows.clone(), TeamSortKey::Spend, true)),
            ["Forge", "Scout", "Ledger"]
        );
        assert_eq!(
            names(sort_rows(rows.clone(), TeamSortKey::Topics, false)),
            ["Ledger", "Scout", "Forge"]
        );
        assert_eq!(
            names(sort_rows(rows.clone(), TeamSortKey::Name, false)),
            ["Forge", "Ledger", "Scout"]
        );
        assert_eq!(names(sort_rows(rows, TeamSortKey::Level, true))[0], "Forge");
    }

    #[test]
    fn the_owner_sorts_above_admins_and_members() {
        let mut owner = row("Ana", 0., 0, true);
        owner.role = TeamRole::Owner;
        let rows = vec![row("Bo", 0., 0, false), row("Cy", 0., 0, true), owner];
        let names = |r: Vec<Row>| r.into_iter().map(|r| r.member.name).collect::<Vec<_>>();
        assert_eq!(
            names(sort_rows(rows, TeamSortKey::Level, true)),
            ["Ana", "Cy", "Bo"]
        );
        assert_eq!(
            [TeamRole::Owner, TeamRole::Admin, TeamRole::Member].map(role_word),
            ["所有者", "管理员", "普通成员"]
        );
    }
}
