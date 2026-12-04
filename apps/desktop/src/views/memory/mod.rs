//! 沉淀 (docs/design/agent-harness.zh.md §7.7): 记得的事 on an AI member's page and
//! 设置 › 团队约定. One board per scope: at the top the newest day's 记忆更新 (新增, 修改,
//! 停用, 可能过时), each line with 撤回; then the memories grouped by kind, each with
//! when it applies, its evidence, where it came from and "⋯" (编辑, 停用); then what was
//! 停用, folded, with 恢复. Nothing asks before it is kept: people correct afterwards.
//! Writers (owners; an AI member for its own) change it, everyone else reads.
//!
//! The same board shows 群里的约定 on a 群's page (its members write it) and 我的偏好 in
//! 设置 (only I read and write it). It shows what the server returns and nothing else: the
//! server leaves out what was learned in a group I am not in. When one person uses the
//! server (盯 4.12) 我的偏好 becomes 我的约定, the team's and mine on one board, and a
//! group's board shows only when an AI member kept something there. Without an AI 服务
//! (盯 4.6) an owner reads that nothing is summed up or tidied, with the way to set it up.

pub mod model;
pub mod scenes;
pub mod sheet;

use std::collections::HashSet;

use gpui::{
    AnyElement, App, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::{
    Disableable as _,
    menu::{DropdownMenu as _, PopupMenuItem},
};

use crate::{
    app::{Changes, Services},
    copy::{fill, memory as c},
    data::{
        AdminError, Change, SessionState,
        memory::{Memory, MemoryDay, MemoryScope, MemoryStatus},
    },
    ui::{
        native::{
            GroupedForm, NativeType as _, PushSize, PushStyle, SectionTitle, feedback, metrics,
            native_colors,
            page::{self, AlertKind},
            push_button, tokens,
        },
        sf_symbols::Sym,
        truncate::TruncText,
    },
    views::settings::widgets,
};

/// Where the board is drawn: a card on the 成员 page, or sections of the settings tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Host {
    Page,
    Settings,
}

pub struct MemoryBoard {
    services: Services,
    scope: MemoryScope,
    host: Host,
    /// The board sits on the 团队管理 content panel, not in the settings
    /// window: its alerts take that panel's fill.
    admin_panel: bool,
    /// The AI member's name (`MemoryScope::Member`).
    name: String,
    memories: Option<Result<Vec<Memory>, AdminError>>,
    day: Option<Result<MemoryDay, AdminError>>,
    /// Bumped per load, so an older answer never lands over a newer one.
    generation: u64,
    loading: bool,
    /// Memories and lines with a request in flight.
    busy: HashSet<String>,
    /// The last 停用, 恢复 or 撤回 the server refused: its title and why.
    failure: Option<(&'static str, AdminError)>,
    show_retired: bool,
    /// One person uses the server ([`model::single_user`]).
    folded: bool,
    /// An owner learned that the server has no AI 服务.
    ai_off: bool,
    /// A person's board while nobody is signed in: it reads and shows nothing.
    signed_out: bool,
    /// Me and the names of members, read from the provider once per change
    /// to the members or the session: a frame reads no store.
    me: std::cell::RefCell<Option<Option<crate::data::Member>>>,
    names: std::cell::RefCell<std::collections::HashMap<String, Option<String>>>,
    /// Cached formatted `(updated_at, meta_line)` per memory id for the current minute bucket
    /// so scroll frames do not call `chrono::Local` or re-format strings per row.
    meta_cache: std::cell::RefCell<MetaCache>,
    _subscriptions: Vec<Subscription>,
}

type MetaCache = (i64, std::collections::HashMap<String, (i64, String)>);

impl MemoryBoard {
    pub fn new(
        services: Services,
        scope: MemoryScope,
        host: Host,
        name: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![cx.subscribe(
            &services.hub,
            |this: &mut Self, _, changes: &Changes, cx| {
                // Who may write follows my level; 我的约定 follows who uses the server.
                // 我的偏好 is the signed-in person's, also after a change of account.
                if changes.any(|c| matches!(c, Change::Members | Change::Session)) {
                    this.me.replace(None);
                    this.names.borrow_mut().clear();
                    this.meta_cache.borrow_mut().1.clear();
                    let rescoped = this.rescope();
                    let folded = this.single_user();
                    if rescoped || folded != this.folded {
                        this.folded = folded;
                        this.load(cx);
                    }
                    cx.notify();
                }
            },
        )];
        let mut this = Self {
            services,
            scope,
            host,
            admin_panel: false,
            name,
            memories: None,
            day: None,
            generation: 0,
            loading: false,
            busy: HashSet::new(),
            failure: None,
            show_retired: false,
            folded: false,
            ai_off: false,
            signed_out: false,
            me: Default::default(),
            names: Default::default(),
            meta_cache: Default::default(),
            _subscriptions: subscriptions,
        };
        this.rescope();
        this.folded = this.single_user();
        this.load(cx);
        this
    }

    pub fn scope(&self) -> &MemoryScope {
        &self.scope
    }

    /// Points a person's board at whoever is signed in now ([`model::scope_for`]); true
    /// when what it reads changed, and then what it showed is dropped.
    fn rescope(&mut self) -> bool {
        let me = self.services.me();
        let (scope, signed_out) = match model::scope_for(&self.scope, me.as_deref()) {
            Some(s) => (s, false),
            None => (self.scope.clone(), true),
        };
        if scope == self.scope && signed_out == self.signed_out {
            return false;
        }
        self.scope = scope;
        self.signed_out = signed_out;
        self.memories = None;
        self.day = None;
        self.busy.clear();
        self.failure = None;
        self.ai_off = false;
        true
    }

    /// True when one person uses the server. Before the first sync the cache holds only
    /// me, so it waits for the connection.
    fn single_user(&self) -> bool {
        let p = &self.services.provider;
        p.connection() != crate::data::ConnectionState::Connecting
            && model::single_user(&p.members())
    }

    /// One person uses the server: 团队约定 has no place of its own, it is in 我的约定.
    pub fn folded(&self) -> bool {
        self.folded
    }

    /// 我的约定: my own board while one person uses the server.
    pub fn folded_mine(&self) -> bool {
        self.folded && matches!(self.scope, MemoryScope::Person(_))
    }

    /// The scopes the board reads: its own, and the team's in 我的约定.
    fn scopes(&self) -> Vec<MemoryScope> {
        let mut out = vec![self.scope.clone()];
        if self.folded_mine() {
            out.push(MemoryScope::Team);
        }
        out
    }

    /// The board's name: 记得的事, 团队约定, 群里的约定, 我的偏好 or 我的约定.
    pub fn title(&self) -> &'static str {
        match &self.scope {
            _ if self.folded_mine() => c::MINE_TITLE,
            MemoryScope::Team => c::TEAM_TITLE,
            MemoryScope::Member(_) => c::MEMORY_TITLE,
            MemoryScope::Group(_) => c::GROUP_TITLE,
            MemoryScope::Person(_) => c::PERSON_TITLE,
        }
    }

    /// A group's board while one person uses the server, with nothing kept: the page
    /// leaves it out, 我的约定 is the one place to write.
    pub fn hidden(&self) -> bool {
        if !(self.folded && matches!(self.scope, MemoryScope::Group(_))) {
            return false;
        }
        let empty_day = match &self.day {
            Some(Ok(d)) => d.updates.is_empty(),
            _ => true,
        };
        matches!(&self.memories, Some(Ok(ms)) if ms.is_empty()) && empty_day
    }

    /// The first answer arrived (or failed).
    pub fn loaded(&self) -> bool {
        self.memories.is_some()
    }

    /// Reads the memories and the newest day's 记忆更新 again; what is shown stays until
    /// the answers arrive.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        if self.signed_out {
            self.loading = false;
            cx.notify();
            return;
        }
        self.loading = true;
        let p = &self.services.provider;
        let reads: Vec<_> = self
            .scopes()
            .iter()
            .map(|s| (p.memories(s), p.memory_updates(s)))
            .collect();
        // Only an owner can read the AI 服务; anyone else is never told (盯 4.6).
        let ai = crate::views::settings::i_am_owner(&self.services).then(|| p.ai_service());
        cx.spawn(async move |this, cx| {
            let mut memories: Result<Vec<Memory>, AdminError> = Ok(Vec::new());
            let mut days: Result<Vec<MemoryDay>, AdminError> = Ok(Vec::new());
            for (ms, day) in reads {
                let ms = ms.await.unwrap_or(Err(AdminError::Other));
                let day = day.await.unwrap_or(Err(AdminError::Other));
                memories = memories.and_then(|mut all| {
                    all.extend(ms?);
                    Ok(all)
                });
                days = days.and_then(|mut all| {
                    all.push(day?);
                    Ok(all)
                });
            }
            let ai_off = match ai {
                Some(reply) => matches!(reply.await, Ok(Ok(s)) if s.provider.is_none()),
                None => false,
            };
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                this.memories = Some(memories);
                this.meta_cache.borrow_mut().1.clear();
                this.day = Some(days.map(model::merge_days));
                this.ai_off = ai_off;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn writer(&self) -> bool {
        self.writer_of(&self.scope)
    }

    fn writer_of(&self, scope: &MemoryScope) -> bool {
        let mut me = self.me.borrow_mut();
        let me = me.get_or_insert_with(|| match self.services.provider.session() {
            SessionState::SignedIn { me, .. } => Some(me),
            _ => None,
        });
        model::can_write(scope, me.as_ref())
    }

    /// The board of 团队管理 › 记忆: it sits on that window's content panel.
    pub fn on_admin_panel(mut self) -> Self {
        self.admin_panel = true;
        self
    }

    /// Whether I may change one memory: by its own scope (我的约定 holds two).
    fn writes(&self, m: &Memory) -> bool {
        match MemoryScope::parse(&m.scope) {
            Some(s) if s != self.scope => self.writer_of(&s),
            _ => self.writer(),
        }
    }

    /// 记一条 shows: I write the board, and a group's board is not folded away.
    fn adds(&self) -> bool {
        !self.signed_out
            && self.writer()
            && !(self.folded && matches!(self.scope, MemoryScope::Group(_)))
    }

    fn name_of(&self, id: &str) -> String {
        self.names
            .borrow_mut()
            .entry(id.to_string())
            .or_insert_with(|| {
                self.services
                    .provider
                    .member(id)
                    .map(|m| crate::ui::avatar::name_beside_avatar(&m.name).to_string())
            })
            .clone()
            .unwrap_or_else(|| {
                if self.name.is_empty() {
                    c::SOMEONE.to_string()
                } else {
                    self.name.clone()
                }
            })
    }

    /// 停用 or 恢复.
    fn set_status(&mut self, id: String, status: MemoryStatus, cx: &mut Context<Self>) {
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.failure = None;
        let reply = self.services.provider.update_memory(
            &id,
            crate::data::memory::MemoryEdit {
                status: Some(status),
                ..Default::default()
            },
        );
        cx.spawn(async move |this, cx| {
            let result = reply.await.unwrap_or(Err(AdminError::Other));
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&id);
                match result {
                    Ok(_) => this.load(cx),
                    Err(e) => this.failure = Some((c::ACTION_FAILED, e)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// 撤回 one line of the day's 记忆更新.
    fn undo(&mut self, id: String, cx: &mut Context<Self>) {
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.failure = None;
        let reply = self.services.provider.undo_memory_update(&id);
        cx.spawn(async move |this, cx| {
            let result = reply.await.unwrap_or(Err(AdminError::Other));
            let _ = this.update(cx, |this, cx| {
                this.busy.remove(&id);
                match result {
                    Ok(_) => this.load(cx),
                    // Someone undid it first: show the day as it is now.
                    Err(AdminError::Conflict) => {
                        this.failure = Some((c::UNDO_FAILED, AdminError::Conflict));
                        this.load(cx);
                    }
                    Err(e) => this.failure = Some((c::UNDO_FAILED, e)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_sheet(&self, original: Option<Memory>, window: &mut Window, cx: &mut Context<Self>) {
        let target = sheet::Target {
            services: self.services.clone(),
            board: cx.entity().downgrade(),
            scope: self.scope.clone(),
            folded: self
                .folded_mine()
                .then(|| self.writer_of(&MemoryScope::Team)),
            host: self.host,
            member_name: self.name.clone(),
        };
        sheet::open(target, original, window, cx);
    }

    /// Opens 记一条, or 编辑 of the newest memory in use (screenshot scenes).
    pub fn open_for_scene(&self, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let original = edit
            .then(|| match &self.memories {
                Some(Ok(ms)) => ms
                    .iter()
                    .find(|m| m.status == MemoryStatus::Active)
                    .cloned(),
                _ => None,
            })
            .flatten();
        self.open_sheet(original, window, cx);
    }

    // --- pieces ---

    fn about(&self, writer: bool) -> SharedString {
        // With no AI 服务 nothing is tidied at night: the line does not
        // promise it under the notice that says so.
        if self.ai_off {
            return match (&self.scope, writer) {
                _ if self.folded_mine() => c::MINE_ABOUT_AI_OFF.into(),
                (MemoryScope::Group(_), _) => c::GROUP_ABOUT_AI_OFF.into(),
                (MemoryScope::Person(_), _) => c::PERSON_ABOUT_AI_OFF.into(),
                (MemoryScope::Team, true) => c::TEAM_ABOUT_AI_OFF.into(),
                (MemoryScope::Team, false) => c::TEAM_ABOUT_READONLY_AI_OFF.into(),
                (MemoryScope::Member(_), true) => {
                    fill(c::MEMORY_ABOUT_AI_OFF, &[("name", &self.name)]).into()
                }
                (MemoryScope::Member(_), false) => {
                    fill(c::MEMORY_ABOUT_READONLY_AI_OFF, &[("name", &self.name)]).into()
                }
            };
        }
        match (&self.scope, writer) {
            _ if self.folded_mine() => c::MINE_ABOUT.into(),
            (MemoryScope::Group(_), _) => c::GROUP_ABOUT.into(),
            (MemoryScope::Person(_), _) => c::PERSON_ABOUT.into(),
            (MemoryScope::Team, true) => c::TEAM_ABOUT.into(),
            (MemoryScope::Team, false) => c::TEAM_ABOUT_READONLY.into(),
            (MemoryScope::Member(_), true) => fill(c::MEMORY_ABOUT, &[("name", &self.name)]).into(),
            (MemoryScope::Member(_), false) => {
                fill(c::MEMORY_ABOUT_READONLY, &[("name", &self.name)]).into()
            }
        }
    }

    fn add_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = push_button(
            self.id("add"),
            c::ADD,
            if self.host == Host::Settings {
                PushStyle::Default
            } else {
                PushStyle::Outline
            },
            PushSize::Small,
            cx,
        );
        // Nothing to add to while the list loads or could not be read
        // (§2.14); the button keeps its place, at 50 %, so the header does
        // not jump.
        crate::ui::native::disabled_push(button, !matches!(self.memories, Some(Ok(_))), cx)
            .on_click(cx.listener(|this, _, window, cx| this.open_sheet(None, window, cx)))
            .into_any_element()
    }

    fn id(&self, part: impl std::fmt::Display) -> ElementId {
        ElementId::Name(format!("{}-{part}", self.id_prefix()).into())
    }

    fn id_prefix(&self) -> &'static str {
        match self.scope {
            MemoryScope::Member(_) => "member-memory",
            MemoryScope::Team => "team-memory",
            MemoryScope::Group(_) => "group-memory",
            MemoryScope::Person(_) => "my-memory",
        }
    }

    /// The rows of one list: inside the card (lines between rows), or a settings group.
    fn frame(&self, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
        match self.host {
            Host::Settings => GroupedForm::new().rows(rows).into_any_element(),
            Host::Page => {
                let k = native_colors(cx);
                let n = rows.len();
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .children(rows.into_iter().enumerate().map(|(i, r)| {
                        div()
                            .w_full()
                            .when(i + 1 < n, |d| d.border_b_1().border_color(k.separator))
                            .child(r)
                    }))
                    .into_any_element()
            }
        }
    }

    /// A list's label (§2.3 group label): 12 medium muted, a count, and text at the right.
    fn label(
        &self,
        title: impl Into<SharedString>,
        count: Option<usize>,
        trailing: Option<AnyElement>,
        cx: &App,
    ) -> AnyElement {
        let k = native_colors(cx);
        self.label_slot()
            .child(
                div()
                    .flex_none()
                    .n_section()
                    .text_color(k.secondary)
                    .child(title.into()),
            )
            .children(count.map(|n| page::count_pill(n, cx)))
            .child(div().flex_1())
            .children(trailing)
            .into_any_element()
    }

    /// The h32 row of a list's label, at the rows' inset.
    fn label_slot(&self) -> gpui::Div {
        div()
            .w_full()
            .h(tokens::height::ROW)
            .when(self.host == Host::Settings, |d| {
                d.px(metrics::FORM_ROW_INSET)
            })
            .flex()
            .items_center()
            .gap(tokens::space::S8)
    }

    fn row_pad(&self) -> gpui::Pixels {
        match self.host {
            Host::Settings => metrics::FORM_ROW_INSET,
            Host::Page => gpui::Pixels::ZERO,
        }
    }

    /// One 记忆更新 line: the change as a badge, the memory's text and what it said before
    /// (or why), then 撤回 or 已撤回.
    fn update_row(
        &self,
        line: model::UpdateLine,
        badge_column: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let busy = self.busy.contains(&line.id);
        let id = line.id.clone();
        // A 可能过时 line asks for a decision: 编辑 and 停用 on the line, for the
        // memory as it is now (none once it is retired or gone).
        let flagged = line
            .can_act
            .then(|| match &self.memories {
                Some(Ok(list)) => list
                    .iter()
                    .find(|m| m.id == line.memory_id && m.status != MemoryStatus::Retired)
                    .cloned(),
                _ => None,
            })
            .flatten();
        // Only a line that still waits for that decision is marked as asking.
        let needs_you = flagged.is_some();
        let trailing: Option<AnyElement> = if line.undone {
            // Its own line box (12 / 16) centered on the first text line.
            Some(
                first_line(
                    tokens::text::META.1,
                    div()
                        .n_subheadline()
                        .text_color(k.secondary)
                        .child(c::UNDONE),
                )
                .into_any_element(),
            )
        } else if let Some(memory) = flagged {
            let busy = self.busy.contains(&memory.id);
            let mid = memory.id.clone();
            let edit = push_button(
                self.id(format!("flag-edit-{}", line.id)),
                c::EDIT,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .disabled(busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sheet(Some(memory.clone()), window, cx)
            }));
            let retire = push_button(
                self.id(format!("flag-retire-{}", line.id)),
                c::RETIRE,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .loading(busy)
            .disabled(busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_status(mid.clone(), MemoryStatus::Retired, cx)
            }));
            Some(
                first_line(
                    tokens::height::SM,
                    div()
                        .flex()
                        .items_center()
                        .gap(tokens::space::S8)
                        .child(edit)
                        .child(retire),
                )
                .into_any_element(),
            )
        } else if line.can_undo {
            Some(
                push_button(
                    self.id(format!("undo-{}", line.id)),
                    c::UNDO,
                    PushStyle::Outline,
                    PushSize::Small,
                    cx,
                )
                .loading(busy)
                .disabled(busy)
                .on_click(cx.listener(move |this, _, _, cx| this.undo(id.clone(), cx)))
                .into_any_element(),
            )
            .map(|b| first_line(tokens::height::SM, b).into_any_element())
        } else {
            None
        };
        div()
            .id(self.id(format!("line-{}", line.id)))
            .w_full()
            .px(self.row_pad())
            .py(tokens::space::S12)
            .flex()
            .items_start()
            .gap(tokens::space::S12)
            .child(div().flex_none().w(badge_column).flex().child(first_line(
                tokens::height::BADGE,
                if needs_you {
                    page::status_badge(page::Status::NeedsYou, line.word, cx)
                } else {
                    page::outline_badge(line.word, cx)
                },
            )))
            .child(
                div()
                    .flex_1()
                    .min_w(gpui::Pixels::ZERO)
                    .flex()
                    .flex_col()
                    .gap(tokens::space::S4)
                    .child(
                        // Three lines at most; a cut text shows whole in its
                        // tooltip, like the detail line under it.
                        crate::ui::truncate::clamped(
                            self.id(format!("line-text-{}", line.id)),
                            line.text.clone(),
                            3,
                        )
                        .n_body()
                        .text_color(if line.undone { k.secondary } else { k.label })
                        .when(line.undone, |d| d.line_through()),
                    )
                    .children(line.detail.clone().map(|d| {
                        TruncText::new(d)
                            .id(self.id(format!("line-detail-{}", line.id)))
                            .n_subheadline()
                            .text_color(k.secondary)
                    })),
            )
            .children(trailing.map(|t| div().flex_none().child(t)))
            .into_any_element()
    }

    /// One memory: its text (with 明天生效 while it waits for the night's 整理), when it
    /// applies, the evidence, where it came from and when, and "⋯".
    fn memory_row(
        &self,
        m: &Memory,
        writer: bool,
        now: crate::data::Millis,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let retired = m.status == MemoryStatus::Retired;
        let minute_bucket = now / 60_000;
        let cached_meta = {
            let mut mc = self.meta_cache.borrow_mut();
            if mc.0 != minute_bucket || mc.1.len() > 2048 {
                mc.0 = minute_bucket;
                mc.1.clear();
            }
            mc.1.get(&m.id)
                .filter(|(at, _)| *at == m.updated_at)
                .map(|(_, s)| s.clone())
        };
        let meta = cached_meta.unwrap_or_else(|| {
            let name = |id: &str| self.name_of(id);
            let formatted = fill(
                c::META,
                &[
                    (
                        "source",
                        &model::source_text(m, &name, self.services.me().as_deref()),
                    ),
                    ("time", &model::row_time(now, m.updated_at)),
                ],
            );
            self.meta_cache
                .borrow_mut()
                .1
                .insert(m.id.clone(), (m.updated_at, formatted.clone()));
            formatted
        });
        let line = |key: &str, text: String| {
            TruncText::new(text)
                .id(self.id(format!("{key}-{}", m.id)))
                .n_subheadline()
                .text_color(k.secondary)
        };
        let menu = writer.then(|| {
            let busy = self.busy.contains(&m.id);
            let this = cx.entity().downgrade();
            let item = m.clone();
            widgets::more_button(self.id(format!("more-{}", m.id)), window, cx)
                .loading(busy)
                .disabled(busy)
                .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
                    let (edit_this, edit_item) = (this.clone(), item.clone());
                    let menu = if item.status == MemoryStatus::Retired {
                        menu
                    } else {
                        menu.item(PopupMenuItem::new(c::EDIT).on_click(move |_, window, cx| {
                            let item = edit_item.clone();
                            let _ =
                                edit_this.update(cx, |b, cx| b.open_sheet(Some(item), window, cx));
                        }))
                    };
                    let (this, id) = (this.clone(), item.id.clone());
                    let (label, status) = if item.status == MemoryStatus::Retired {
                        (c::RESTORE, MemoryStatus::Active)
                    } else {
                        (c::RETIRE, MemoryStatus::Retired)
                    };
                    menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let id = id.clone();
                        let _ = this.update(cx, |b, cx| b.set_status(id, status, cx));
                    }))
                })
                .into_any_element()
        });
        div()
            .id(self.id(format!("item-{}", m.id)))
            .w_full()
            .px(self.row_pad())
            .py(tokens::space::S12)
            .flex()
            .items_start()
            .gap(tokens::space::S12)
            .child(
                div()
                    .flex_1()
                    .min_w(gpui::Pixels::ZERO)
                    .flex()
                    .flex_col()
                    .gap(tokens::space::S4)
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(tokens::space::S8)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(gpui::Pixels::ZERO)
                                    .n_body()
                                    .text_color(if retired { k.secondary } else { k.label })
                                    .child(m.text.clone()),
                            )
                            .when(m.status == MemoryStatus::Pending, |d| {
                                // On the settings GroupBox the badge's own
                                // muted fill is the group's fill.
                                d.child(first_line(
                                    tokens::height::BADGE,
                                    page::status_badge_on(
                                        page::Status::Queued,
                                        c::PENDING,
                                        self.host == Host::Settings,
                                        cx,
                                    ),
                                ))
                            }),
                    )
                    .children(
                        m.when
                            .as_ref()
                            .map(|w| line("when", fill(c::WHEN, &[("when", w)]))),
                    )
                    .children(
                        m.note
                            .as_ref()
                            .map(|n| line("note", fill(c::NOTE, &[("note", n)]))),
                    )
                    .child(line("meta", meta)),
            )
            .children(menu.map(|m| first_line(tokens::height::SM, m)))
            .into_any_element()
    }

    /// 记忆更新 of the newest day: its label with the summary, then the lines.
    fn updates_block(
        &self,
        day: &MemoryDay,
        writer: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let k = native_colors(cx);
        let label = match &day.day {
            Some(d) => fill(
                c::UPDATES_TITLE_DAY,
                &[(
                    "day",
                    &model::day_label(d, crate::selftest::clock::local_now().date_naive()),
                )],
            ),
            None => c::UPDATES_TITLE.to_string(),
        };
        let body = if day.updates.is_empty() {
            // Settings shows its own empty line; the member card stays quiet.
            if self.host == Host::Page {
                return None;
            }
            widgets::list_empty(Sym::Book, c::UPDATES_EMPTY, None, cx).into_any_element()
        } else {
            // One text edge for the day: the column is only as wide as the
            // widest badge the day shows. The English screenshots' words
            // (Added) do not fit the two-character column.
            let lines: Vec<_> = day
                .updates
                .iter()
                .map(|u| {
                    let writes = match u.after.as_ref().or(u.before.as_ref()) {
                        Some(m) => self.writes(m),
                        None => writer,
                    };
                    model::update_line(u, writes)
                })
                .collect();
            let wide =
                lines.iter().any(|l| l.word == c::CHANGE_FLAGGED) || crate::selftest::english::on();
            let badge_column = if wide {
                BADGE_COLUMN
            } else {
                tokens::size::MEMORY_BADGE_COLUMN_COMPACT
            };
            let rows = lines
                .into_iter()
                .map(|line| self.update_row(line, badge_column, cx))
                .collect();
            self.frame(rows, cx)
        };
        let summary = model::summary(day).map(|s| {
            div()
                .n_subheadline()
                .text_color(k.secondary)
                .child(s)
                .into_any_element()
        });
        Some(
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(self.label(label, None, summary, cx))
                .child(body)
                .into_any_element(),
        )
    }

    /// The kind groups, then 已停用 (folded).
    fn lists_block(
        &self,
        lists: &model::Lists<'_>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let now = self.services.provider.clock_now();
        let mut out: Vec<AnyElement> = Vec::new();
        for g in &lists.groups {
            let rows = g
                .items
                .iter()
                .map(|m| self.memory_row(m, self.writes(m), now, window, cx))
                .collect();
            out.push(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(self.label(g.title, Some(g.items.len()), None, cx))
                    .child(self.frame(rows, cx))
                    .into_any_element(),
            );
        }
        if !lists.retired.is_empty() {
            let open = self.show_retired;
            let toggle = push_button(
                self.id("retired-toggle"),
                if open {
                    c::HIDE_RETIRED
                } else {
                    c::SHOW_RETIRED
                },
                PushStyle::Ghost,
                PushSize::Small,
                cx,
            )
            // The app's disclosure: right while folded, down while open.
            .icon(crate::ui::icons::labeled_button_sym(
                if open {
                    Sym::ChevronDown
                } else {
                    Sym::ChevronRight
                },
                crate::ui::SymSize::INLINE,
            ))
            .on_click(cx.listener(|this, _, _, cx| {
                this.show_retired = !this.show_retired;
                cx.notify();
            }))
            .into_any_element();
            let mut block = div().w_full().flex().flex_col().child(self.label(
                c::RETIRED,
                Some(lists.retired.len()),
                Some(toggle),
                cx,
            ));
            if open {
                let rows = lists
                    .retired
                    .iter()
                    .map(|m| self.memory_row(m, self.writes(m), now, window, cx))
                    .collect();
                block = block.child(self.frame(rows, cx));
            }
            out.push(block.into_any_element());
        }
        out
    }

    /// An alert of the board on its surface: inside the 成员 page's card it
    /// takes the card's fill, in settings it sits on the window.
    fn alert_surface(
        &self,
        alert: gpui::Stateful<gpui::Div>,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        match self.host {
            Host::Page => page::on_card(alert, cx),
            Host::Settings => alert,
        }
    }

    fn failure_alert(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, e) = self.failure?;
        Some(
            self.alert_surface(
                page::page_alert(
                    self.id("action-failed"),
                    AlertKind::Error,
                    title,
                    Some(widgets::error_text(e).into()),
                    None,
                    cx,
                ),
                cx,
            )
            .bg(self.alert_fill(cx))
            .into_any_element(),
        )
    }

    /// An alert's fill: the card's on a page (the board is a card there),
    /// the window's in Settings.
    fn alert_fill(&self, cx: &App) -> gpui::Hsla {
        let k = native_colors(cx);
        match self.host {
            Host::Page => k.sheet,
            Host::Settings if self.admin_panel => k.admin_panel(),
            Host::Settings => k.content,
        }
    }

    fn load_failed(&self, e: AdminError, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.loading;
        // An older server has no such list: 重试 cannot help, and it is not
        // a failure of this page, so the alert is neutral and has no action.
        let unsupported = e == AdminError::Unsupported;
        self.alert_surface(
            page::page_alert(
                self.id("failed"),
                page::admin_alert_kind(e),
                match self.scope {
                    _ if self.folded_mine() => c::MINE_FAILED,
                    MemoryScope::Team => c::TEAM_FAILED,
                    MemoryScope::Member(_) => c::MEMBER_FAILED,
                    MemoryScope::Group(_) => c::GROUP_FAILED,
                    MemoryScope::Person(_) => c::PERSON_FAILED,
                },
                Some(widgets::error_text(e).into()),
                (!unsupported).then(|| {
                    push_button(
                        self.id("retry"),
                        c::RETRY,
                        PushStyle::Outline,
                        PushSize::Small,
                        cx,
                    )
                    .loading(busy)
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx)))
                    .into_any_element()
                }),
                cx,
            ),
            cx,
        )
        .bg(self.alert_fill(cx))
        .into_any_element()
    }

    /// 团队约定 in the admin window with nothing at all: the board is the whole page
    /// there, so it takes the page's Empty state (§2.13) and 记一条 moves into it.
    fn page_empty(&self) -> bool {
        self.admin_panel
            && matches!(&self.memories, Some(Ok(m)) if m.is_empty())
            && !matches!(&self.day, Some(Ok(d)) if !d.updates.is_empty())
    }

    /// Nothing kept yet. 记一条 sits in the header already, so the line has no action.
    fn empty(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.page_empty() {
            let mut state = feedback::Empty::new(Sym::Book, c::TEAM_EMPTY_TITLE)
                .description(c::TEAM_EMPTY_BODY)
                .wide();
            if self.adds() {
                state = state.action(self.add_button(cx));
            }
            return state.into_any_element();
        }
        let text: SharedString = match &self.scope {
            _ if self.folded_mine() => c::MINE_EMPTY.into(),
            MemoryScope::Team => c::TEAM_EMPTY.into(),
            MemoryScope::Member(_) => fill(c::MEMBER_EMPTY, &[("name", &self.name)]).into(),
            MemoryScope::Group(_) => c::GROUP_EMPTY.into(),
            MemoryScope::Person(_) => c::PERSON_EMPTY.into(),
        };
        let action = None;
        match self.host {
            Host::Settings => GroupedForm::new()
                .row(widgets::list_empty(Sym::Book, text, action, cx))
                .into_any_element(),
            Host::Page => page::compact_empty(Sym::Book, text, action, cx).into_any_element(),
        }
    }

    /// The loading state in the shape of the loaded board (§2.14): a group
    /// label, then rows of a title line and two meta lines with the "⋯" at
    /// the right, at the real row pitch and with the list's own separators.
    fn skeleton(&self, cx: &App) -> AnyElement {
        use crate::ui::native::Bone;
        // On the settings GroupBox the bones take the stronger fill.
        let on_fill = self.host == Host::Settings;
        let bone = |size: (gpui::Pixels, gpui::Pixels), w: f32| {
            div()
                .w_full()
                .h(size.1)
                .flex()
                .items_center()
                .child(Bone::new().on_fill(on_fill).h(size.0).w(gpui::relative(w)))
        };
        let rows = [0.7, 0.52, 0.62]
            .into_iter()
            .map(|w| {
                div()
                    .w_full()
                    .px(self.row_pad())
                    .py(tokens::space::S12)
                    .flex()
                    .items_start()
                    .gap(tokens::space::S12)
                    .child(
                        div()
                            .flex_1()
                            .min_w(gpui::Pixels::ZERO)
                            .flex()
                            .flex_col()
                            .gap(tokens::space::S4)
                            .child(bone(tokens::text::UI, w))
                            .child(bone(tokens::text::META, w * 0.6))
                            .child(bone(tokens::text::META, w * 0.45)),
                    )
                    .child(first_line(
                        tokens::height::SM,
                        Bone::new()
                            .on_fill(on_fill)
                            .size(tokens::height::SM)
                            .rounded(tokens::radius::ITEM),
                    ))
                    .into_any_element()
            })
            .collect();
        let label = div()
            .flex_none()
            .w(BADGE_COLUMN)
            .child(Bone::new().on_fill(false).h(tokens::text::META.0));
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(self.label_slot().child(label))
            .child(self.frame(rows, cx))
            .into_any_element()
    }

    /// The kind groups this board shows, in order.
    fn kind_order(&self) -> &'static [crate::data::memory::MemoryKind] {
        model::kind_order(&self.scope, self.folded_mine())
    }

    /// No AI 服务 on the server (盯 4.6): nothing is summed up after work and nothing is
    /// tidied at night. Only an owner learns it, and gets the way to the setting.
    fn ai_off_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.ai_off {
            return None;
        }
        let services = self.services.clone();
        Some(
            self.alert_surface(
                page::page_alert(
                    self.id("ai-off"),
                    AlertKind::Info,
                    c::AI_OFF_TITLE,
                    Some(c::AI_OFF_BODY.into()),
                    Some(
                        push_button(
                            self.id("ai-off-setup"),
                            c::AI_OFF_SETUP,
                            PushStyle::Outline,
                            PushSize::Small,
                            cx,
                        )
                        .on_click(move |_, _, cx| {
                            crate::views::admin::open_at(
                                services.clone(),
                                crate::views::admin::AdminPage::Ai,
                                cx,
                            )
                        })
                        .into_any_element(),
                    ),
                    cx,
                ),
                cx,
            )
            .bg(self.alert_fill(cx))
            .into_any_element(),
        )
    }

    /// Everything under the header: the failure of an action, 记忆更新 and the lists; or
    /// the loading, failed or empty state.
    fn body(&self, writer: bool, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        if self.signed_out {
            return out;
        }
        out.extend(self.failure_alert(cx));
        out.extend(self.ai_off_notice(cx));
        let memories = match &self.memories {
            None => {
                out.push(self.skeleton(cx));
                return out;
            }
            Some(Err(e)) => {
                out.push(self.load_failed(*e, cx));
                return out;
            }
            Some(Ok(m)) => m.clone(),
        };
        let day = match &self.day {
            Some(Ok(d)) => d.clone(),
            // The lists still show when only the day could not be read.
            _ => MemoryDay::default(),
        };
        if memories.is_empty() && day.updates.is_empty() {
            out.push(self.empty(cx));
            return out;
        }
        out.extend(self.updates_block(&day, writer, cx));
        let lists = model::lists_in(self.kind_order(), &memories);
        if lists.groups.is_empty() {
            out.push(self.empty(cx));
        }
        out.extend(self.lists_block(&lists, window, cx));
        out
    }
}

/// A control of height `h` beside a row's text, centered on the row's first
/// line (14 / 20) instead of hanging from its top: the rows are top-aligned
/// because their text runs to several lines.
fn first_line(h: gpui::Pixels, el: impl IntoElement) -> gpui::Div {
    div()
        .flex_none()
        .mt((tokens::text::UI.1 - h) / 2.)
        .child(el)
}

/// The badge column of a 记忆更新 line: the widest badge (可能过时 with its mark)
/// fits, and every line's text starts at one x.
const BADGE_COLUMN: gpui::Pixels = tokens::size::MEMORY_BADGE_COLUMN;

impl Render for MemoryBoard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let writer = self.writer();
        let body = self.body(writer, window, cx);
        let action = self.adds().then(|| self.add_button(cx));
        crate::selftest::drawn::mark(
            "memory-board",
            format!(
                "scope={} writer={writer} loaded={} folded={} ai_off={}",
                self.scope.wire(),
                self.memories.is_some(),
                self.folded,
                self.ai_off
            ),
        );
        match self.host {
            Host::Page => page::titled_card(
                self.id_prefix(),
                self.title(),
                Some(self.about(writer)),
                action,
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(tokens::space::S16)
                    .children(body),
                None,
                cx,
            )
            .into_any_element(),
            Host::Settings => {
                let count = match &self.memories {
                    Some(Ok(ms)) => Some(
                        ms.iter()
                            .filter(|m| {
                                matches!(m.status, MemoryStatus::Active | MemoryStatus::Pending)
                            })
                            .count() as u32,
                    ),
                    _ => None,
                };
                let mut header = SectionTitle::new(self.title()).description(self.about(writer));
                if let Some(n) = count {
                    header = header.count(n);
                }
                if let Some(a) = action.filter(|_| !self.page_empty()) {
                    header = header.action(a);
                }
                widgets::pane()
                    // The admin window starts its pages at its own top inset.
                    .when(self.admin_panel, |d| d.pt(metrics::HAIRLINE))
                    .child(widgets::section(
                        header,
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(tokens::space::S16)
                            .children(body),
                    ))
                    .into_any_element()
            }
        }
    }
}
