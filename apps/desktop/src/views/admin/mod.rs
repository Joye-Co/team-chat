//! 团队管理 (owners only): its own window with the team admin sidebar (团队, 机器, 账号与密钥,
//! 团队设置). In this change only 机器 › <machine> › 概览 is live (docs/protocol.md, "Machine
//! monitor"); the other pages are listed and disabled until they land. It is a 开发者视图-level
//! screen, so VM, CLI and token are allowed words.
//!
//! The way in is one action, [`OpenTeamAdmin`] (⌥⌘,), from the sidebar's account menu and the
//! card on top of 设置 › 通用; both show only to owners. The window asks the server every 5
//! seconds while it is open.

mod accounts;
mod activity;
mod fleet;
mod home;
mod model;
mod overview;
pub mod scenes;
mod spark;
mod team;
mod this_computer;
mod usage;

use std::time::Duration;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled, Subscription, Task, TitlebarOptions,
    Window, WindowBounds, WindowOptions, div, point, prelude::FluentBuilder as _, size,
};
use gpui_component::Disableable as _;

use chat_core::proto::MachineMonitor;

use crate::{
    app::Changes,
    app::Services,
    copy::{admin as m, fill},
    data::{AdminError, Change, MachineInfo},
    theme,
    ui::{
        MemberAvatar, Sym,
        icons::sym as sym_icon,
        native::{
            Alert, AlertTone, Empty, NativeType as _, PushSize, PushStyle, Segment, Segmented,
            SidebarFooter, SidebarRow, TruncText, group_label, native_colors, push_button,
            sidebar_panel,
            tokens::{height, monitor as t, radius, space},
        },
        sf_symbols::SymSize,
    },
    views::settings::{i_am_owner, widgets::answer},
};

pub use accounts::Page as AdminPage;
pub use model::{Range, cli_name};

gpui::actions!(
    admin,
    [
        /// 团队管理… (owners, ⌥⌘,): opens the 团队管理 window, or brings it to the front.
        OpenTeamAdmin
    ]
);

/// How often the open window asks for fresh numbers.
const REFRESH_EVERY: Duration = Duration::from_secs(5);

/// Binds [`OpenTeamAdmin`] and ⌥⌘,. The window itself checks again that I am an owner.
pub fn install(services: Services, cx: &mut App) {
    cx.bind_keys([gpui::KeyBinding::new(
        crate::secondary!("alt-,"),
        OpenTeamAdmin,
        None,
    )]);
    cx.on_action(move |_: &OpenTeamAdmin, cx| {
        if i_am_owner(&services) {
            open(services.clone(), cx)
        }
    });
}

/// The open monitor window, so the command never opens a second one.
#[derive(Default)]
struct AdminWindow(Option<(AnyWindowHandle, gpui::WeakEntity<AdminView>)>);

impl Global for AdminWindow {}

/// Opens the monitor window, or brings the open one to the front.
pub fn open(services: Services, cx: &mut App) {
    open_with(services, None, cx);
}

/// Opens 团队管理 at `page` (Settings sends 成员, 团队约定 and 机器 here).
pub fn open_at(services: Services, page: AdminPage, cx: &mut App) {
    open_with(services, Some(page), cx);
}

/// 改每周预算… on a budget card: 团队管理 › 用量 with that AI member's budget editor open.
pub fn open_budget(services: Services, member_id: String, cx: &mut App) {
    if !i_am_owner(&services) {
        return;
    }
    open_with(services, Some(AdminPage::Usage), cx);
    if let Some((handle, view)) = cx.try_global::<AdminWindow>().and_then(|w| w.0.clone()) {
        let _ = handle.update(cx, |_, _, cx| {
            let _ = view.update(cx, |v, cx| {
                v.usage.budget_for = Some(member_id);
                v.usage.budget_error = None;
                cx.notify();
            });
        });
    }
}

fn open_with(services: Services, page: Option<AdminPage>, cx: &mut App) {
    if !i_am_owner(&services) {
        return;
    }
    if let Some((handle, view)) = cx.try_global::<AdminWindow>().and_then(|w| w.0.clone())
        && handle
            .update(cx, |_, window, cx| {
                window.activate_window();
                if let Some(p) = page {
                    let _ = view.update(cx, |v, cx| v.open_page(p, window, cx));
                }
            })
            .is_ok()
    {
        return;
    }
    if let Ok((handle, view)) = open_window_at(services, page, true, cx) {
        cx.set_global(AdminWindow(Some((handle, view.downgrade()))));
    }
}

pub fn open_window(
    services: Services,
    focus: bool,
    cx: &mut App,
) -> Result<(AnyWindowHandle, Entity<AdminView>), String> {
    open_window_at(services, None, focus, cx)
}

pub fn open_window_at(
    services: Services,
    page: Option<AdminPage>,
    focus: bool,
    cx: &mut App,
) -> Result<(AnyWindowHandle, Entity<AdminView>), String> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(t::WINDOW_WIDTH, t::WINDOW_HEIGHT),
            cx,
        ))),
        window_min_size: Some(size(t::MIN_WIDTH, t::MIN_HEIGHT)),
        titlebar: Some(TitlebarOptions {
            title: Some(m::WINDOW_TITLE.into()),
            appears_transparent: true,
            traffic_light_position: Some(point(theme::TRAFFIC_LIGHTS.0, theme::TRAFFIC_LIGHTS.1)),
        }),
        window_background: gpui::WindowBackgroundAppearance::Opaque,
        focus,
        show: true,
        ..Default::default()
    };
    let initial = page.unwrap_or_default();
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| AdminView::new_at(services, initial, window, cx))
    })
    .map_err(|e| e.to_string())
}

/// A load that has not answered, answered, or failed.
#[derive(Clone, Debug, PartialEq)]
enum Load {
    Idle,
    Busy,
    Failed(String),
}

#[derive(Clone, Default)]
pub(super) struct SidebarSnap {
    pub(super) members: Vec<crate::data::Member>,
    me: Option<crate::data::Member>,
    role: Option<crate::data::TeamRole>,
    solo: bool,
    active_members: u32,
    team_memory: bool,
}

impl SidebarSnap {
    fn read(services: &Services) -> Self {
        let p = &services.provider;
        let all = p.members();
        let active_members = all.iter().filter(|x| !x.deactivated).count() as u32;
        let solo = crate::views::settings::solo_in(&all);
        let folded = p.connection() != crate::data::ConnectionState::Connecting
            && crate::views::memory::model::single_user(&all);
        let (me, role) = match p.session() {
            crate::data::SessionState::SignedIn { me, .. } => {
                let newest = all
                    .iter()
                    .find(|m| m.id == me.id)
                    .cloned()
                    .unwrap_or_else(|| me.clone());
                let role = crate::data::TeamRole::of(&newest, &all);
                (Some(me), Some(role))
            }
            _ => (None, None),
        };
        Self {
            members: all,
            me,
            role,
            solo,
            active_members,
            team_memory: !folded,
        }
    }
}

pub struct AdminView {
    services: Services,
    owner: bool,
    window_active: bool,
    sidebar_snap: SidebarSnap,
    machines: Option<Vec<MachineInfo>>,
    selected: Option<String>,
    range: Range,
    sort: model::Sort,
    data: Option<MachineMonitor>,
    /// The machine and range `data` is for.
    data_for: Option<(String, Range)>,
    load: Load,
    scroll: ScrollHandle,
    /// The sidebar's page list, which scrolls above the account footer when the window is short.
    nav_scroll: ScrollHandle,
    _poll: Task<()>,
    _subs: Vec<Subscription>,
    /// The live page: 概览, 订阅账号 or API 密钥.
    page: accounts::Page,
    acct: accounts::State,
    fleet: fleet::Fleet,
    activity: activity::Activity,
    usage: usage::Usage,
    team: team::Team,
    /// The panes that moved here from Settings, lazily constructed when first opened.
    rules: Option<Entity<crate::views::settings::members::MembersPage>>,
    memory: Option<Entity<crate::views::memory::MemoryBoard>>,
    ai: Option<Entity<crate::views::settings::ai_service::AiServicePanel>>,
    /// 模型, under AI 服务 on the same page.
    models: Option<Entity<crate::views::settings::worker_models::WorkerModelsPanel>>,
    pending_page_refresh: bool,
}

impl AdminView {
    fn page_polls_machines(page: accounts::Page) -> bool {
        !matches!(
            page,
            accounts::Page::Ai
                | accounts::Page::Rules
                | accounts::Page::Memory
                | accounts::Page::Activity
        )
    }

    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_at(services, accounts::Page::default(), window, cx)
    }

    pub fn new_at(
        services: Services,
        initial_page: accounts::Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner = i_am_owner(&services);
        let sidebar_snap = SidebarSnap::read(&services);
        let poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_EVERY).await;
                if this
                    .update(cx, |this, cx| {
                        if this.window_active && Self::page_polls_machines(this.page) {
                            this.refresh(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let subs = vec![
            theme::follow_system(window, cx),
            cx.subscribe(
                &services.hub,
                |this: &mut Self, _, changes: &Changes, cx| {
                    if changes.any(|c| {
                        matches!(c, Change::Members | Change::Session | Change::Connection)
                    }) {
                        this.sidebar_snap = SidebarSnap::read(&this.services);
                        let owner = i_am_owner(&this.services);
                        if owner != this.owner {
                            this.owner = owner;
                            this.refresh(cx);
                        }
                        cx.notify();
                    }
                },
            ),
            cx.observe_window_activation(window, |this, window, cx| {
                let active = window.is_window_active();
                let became_active = active && !this.window_active;
                this.window_active = active;
                if became_active && Self::page_polls_machines(this.page) {
                    this.refresh(cx);
                }
                cx.notify();
            }),
        ];
        let mut this = Self {
            services,
            owner,
            window_active: window.is_window_active(),
            sidebar_snap,
            machines: None,
            selected: None,
            range: Range::default(),
            sort: model::Sort::default(),
            data: None,
            data_for: None,
            load: Load::Idle,
            scroll: ScrollHandle::new(),
            nav_scroll: ScrollHandle::new(),
            page: initial_page,
            acct: accounts::State::default(),
            fleet: fleet::Fleet::default(),
            activity: activity::Activity::default(),
            usage: usage::Usage::default(),
            team: team::Team::default(),
            rules: None,
            memory: None,
            ai: None,
            models: None,
            pending_page_refresh: false,
            _poll: poll,
            _subs: subs,
        };
        let created = this.ensure_page_entities(initial_page, window, cx);
        this.refresh_lazy_page(initial_page, created, window, cx);
        match initial_page {
            accounts::Page::Activity => this.fetch_activity(false, cx),
            accounts::Page::Usage => this.fetch_usage(cx),
            accounts::Page::Members => this.fetch_team(cx),
            _ => {}
        }
        this.refresh(cx);
        this
    }

    pub(super) fn ensure_page_entities(
        &mut self,
        page: accounts::Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use crate::views::settings::members::{MembersPage, MembersPart};
        match page {
            accounts::Page::Accounts => {
                self.acct.ensure_code(window, cx);
                false
            }
            accounts::Page::Keys => {
                self.acct.ensure_keys(window, cx);
                false
            }
            accounts::Page::Usage => {
                self.usage.ensure_budget(window, cx);
                false
            }
            accounts::Page::Members => {
                if let Some(sub) = self.team.ensure_search(window, cx) {
                    self._subs.push(sub);
                }
                false
            }
            accounts::Page::Rules if self.rules.is_none() => {
                let s = self.services.clone();
                self.rules =
                    Some(cx.new(|cx| MembersPage::new_part(s, MembersPart::Rules, window, cx)));
                true
            }
            accounts::Page::Memory if self.memory.is_none() => {
                let s = self.services.clone();
                self.memory = Some(cx.new(|cx| {
                    crate::views::memory::MemoryBoard::new(
                        s,
                        crate::data::memory::MemoryScope::Team,
                        crate::views::memory::Host::Settings,
                        String::new(),
                        cx,
                    )
                }));
                true
            }
            accounts::Page::Ai if self.ai.is_none() || self.models.is_none() => {
                if self.ai.is_none() {
                    let s = self.services.clone();
                    self.ai = Some(cx.new(|cx| {
                        crate::views::settings::ai_service::AiServicePanel::new(s, window, cx)
                    }));
                }
                if self.models.is_none() {
                    let s = self.services.clone();
                    self.models = Some(cx.new(|cx| {
                        crate::views::settings::worker_models::WorkerModelsPanel::new(s, window, cx)
                    }));
                }
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn has_lazy_panes(&self) -> (bool, bool, bool, bool) {
        (
            self.rules.is_some(),
            self.memory.is_some(),
            self.ai.is_some(),
            self.models.is_some(),
        )
    }

    /// Asks for the machine list (the first time, or when it failed), then the monitor of the
    /// selected machine.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.owner || self.load == Load::Busy {
            return;
        }
        let had_selected = self.selected.is_some();
        if self.page == accounts::Page::Keys && had_selected {
            self.fetch_secrets(cx);
        }
        self.load = Load::Busy;
        let list = self.services.provider.machines();
        cx.spawn(async move |this, cx| {
            let result = answer(list).await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(list) => {
                    let keep = this
                        .selected
                        .as_ref()
                        .filter(|id| list.iter().any(|x| &x.id == *id))
                        .cloned();
                    this.selected = keep.or_else(|| {
                        list.iter()
                            .find(|x| x.connected)
                            .or(list.first())
                            .map(|x| x.id.clone())
                    });
                    this.machines = Some(list);
                    match this.page {
                        // These read the machines' monitors (logins, who is at work), which
                        // need the machine list that just came in.
                        accounts::Page::Machines
                        | accounts::Page::Usage
                        | accounts::Page::Members => this.fetch_fleet(cx),
                        accounts::Page::Home => this.fetch_home(cx),
                        // Opened before the first machine list: the keys had no machine
                        // to read yet, and would stay a skeleton until the next poll.
                        accounts::Page::Keys if !had_selected || this.acct.secrets.is_none() => {
                            this.fetch_secrets(cx)
                        }
                        _ => {}
                    }
                    // The sidebar counts the keys before their page was opened.
                    if this.page != accounts::Page::Keys && this.loaded_secrets().is_none() {
                        this.fetch_secrets(cx);
                    }
                    this.fetch(cx);
                }
                Err(e) => {
                    this.load = Load::Failed(error_text(e));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.selected.clone() else {
            self.load = Load::Idle;
            cx.notify();
            return;
        };
        let range = self.range;
        let reply = self
            .services
            .provider
            .machine_monitor(&id, range.wire(), day_start());
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                // A reply for another machine or range is old: drop it.
                if this.selected.as_deref() != Some(id.as_str()) || this.range != range {
                    this.load = Load::Idle;
                    return;
                }
                match result {
                    Ok(d) => {
                        this.data = Some(d);
                        this.data_for = Some((id, range));
                        this.load = Load::Idle;
                    }
                    Err(e) => this.load = Load::Failed(error_text(e)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select_machine(&mut self, id: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(id.as_str()) {
            return;
        }
        self.selected = Some(id);
        self.data = None;
        self.data_for = None;
        self.load = Load::Idle;
        self.refresh(cx);
    }

    fn set_range(&mut self, range: Range, cx: &mut Context<Self>) {
        if self.range == range {
            return;
        }
        self.range = range;
        self.load = Load::Idle;
        self.refresh(cx);
    }

    pub(crate) fn sort_by(&mut self, key: model::SortKey, cx: &mut Context<Self>) {
        self.sort = self.sort.click(key);
        cx.notify();
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.load = Load::Idle;
        self.refresh(cx);
    }

    /// The 重试 of a page's load-failure Alert (COMPLETENESS E1). `run` clears the page's
    /// error, so the skeleton shows, and fetches again.
    pub(super) fn retry_action(
        id: &'static str,
        run: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui_component::button::Button {
        let view = cx.entity();
        push_button(id, m::RETRY, PushStyle::Outline, PushSize::Small, cx).on_click(
            move |_, _, cx| {
                view.update(cx, |v, cx| {
                    run(v, cx);
                    cx.notify();
                })
            },
        )
    }

    /// The selected computer's name, as the page subtitles say it.
    pub(super) fn selected_machine_name(&self) -> String {
        self.machine()
            .map(|x| x.name.clone())
            .or_else(|| self.current().map(|d| d.machine.name.clone()))
            .unwrap_or_default()
    }

    fn machine(&self) -> Option<&MachineInfo> {
        let id = self.selected.as_deref()?;
        self.machines.as_ref()?.iter().find(|x| x.id == id)
    }

    /// The data of the selected machine; data of the previous range stays shown while the new
    /// one loads.
    fn current(&self) -> Option<&MachineMonitor> {
        let (id, _) = self.data_for.as_ref()?;
        (self.selected.as_deref() == Some(id.as_str()))
            .then_some(self.data.as_ref())
            .flatten()
    }

    /// A 要注意 row was opened: its computer, then its page.
    fn open_attention(
        &mut self,
        target: &model::AttentionTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((group, topic)) = target.topic.clone() {
            self.services
                .nav
                .update(cx, |nav, cx| nav.open_topic(group.into(), topic.into(), cx));
            crate::views::nav::show_main_window(cx);
            return;
        }
        if let Some(id) = target.machine.clone() {
            self.select_machine(id, cx);
        }
        self.open_page(target.page, window, cx);
    }

    fn member_name(&self, id: &str) -> String {
        self.services
            .provider
            .member(id)
            .map(|x| x.name)
            .unwrap_or_else(|| m::UNKNOWN_MEMBER.to_string())
    }
}

/// Local midnight in ms: 今天 for the server.
pub(crate) fn day_start() -> u64 {
    crate::selftest::clock::local_now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|t| t.and_local_timezone(chrono::Local).single())
        .map(|t| t.timestamp_millis().max(0) as u64)
        .unwrap_or(0)
}

fn now_ms() -> u64 {
    crate::selftest::clock::local_now()
        .timestamp_millis()
        .max(0) as u64
}

/// "10:42:30" in local time.
fn clock(ms: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

/// "10:31" in local time.
/// "11月8日 19:20" in local time.
fn clock_day(ms: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| {
            crate::copy::fill(
                crate::copy::common::MONTH_DAY_TIME,
                &[
                    ("m", &t.format("%-m").to_string()),
                    ("d", &t.format("%-d").to_string()),
                    ("time", &t.format("%H:%M").to_string()),
                ],
            )
        })
        .unwrap_or_default()
}

fn clock_short(ms: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

fn error_text(e: AdminError) -> String {
    crate::views::settings::widgets::error_text(e).to_string()
}

impl Render for AdminView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.window_body(window, cx).into_any_element();
        crate::ui::native::window_chrome::framed(m::WINDOW_TITLE, body, window, cx)
    }
}

impl AdminView {
    /// The window's content, under the caption strip off the Mac.
    fn window_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.window_active = window.is_window_active();
        let created = self.ensure_page_entities(self.page, window, cx);
        if std::mem::take(&mut self.pending_page_refresh) || created {
            self.refresh_lazy_page(self.page, created, window, cx);
        }
        self.sync_budget_field(window, cx);
        let k = native_colors(cx);
        div()
            .id("admin-root")
            .size_full()
            .flex()
            .bg(k.admin_window())
            .text_color(k.label)
            .n_body()
            .child(self.sidebar(window, cx))
            .child(
                // The content floats on the window: inset from the top, right and bottom edges.
                div()
                    .flex_1()
                    .min_w(gpui::Pixels::ZERO)
                    .h_full()
                    .pr(t::PANEL_INSET)
                    .pb(t::PANEL_INSET)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("admin-drag")
                            .flex_none()
                            .h(t::PANEL_INSET)
                            .w_full()
                            .on_mouse_down(MouseButton::Left, |e, window, _| {
                                if e.click_count >= 2 {
                                    window.titlebar_double_click();
                                } else {
                                    window.start_window_move();
                                }
                            }),
                    )
                    .child(
                        content_panel(cx).child(self.toolbar(window, cx)).child(
                            div()
                                .id("admin-scroll")
                                .flex_1()
                                .min_h(gpui::Pixels::ZERO)
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .child(self.body(window, cx)),
                        ),
                    ),
            )
    }
}

/// The floating content panel: content fill, radius 12, a 1 px outline and, in light mode, a
/// faint shadow.
fn content_panel(cx: &gpui::App) -> gpui::Div {
    let k = native_colors(cx);
    let mut s = if k.is_dark() {
        vec![]
    } else {
        crate::ui::native::tokens::shadow::xs()
    };
    s.push(crate::ui::native::tokens::shadow::line(k.label.opacity(
        if k.is_dark() {
            t::PANEL_OUTLINE_DARK
        } else {
            t::PANEL_OUTLINE_LIGHT
        },
    )));
    div()
        .flex_1()
        .min_h(gpui::Pixels::ZERO)
        .w_full()
        .flex()
        .flex_col()
        .rounded(t::PANEL_RADIUS)
        .bg(k.admin_panel())
        .shadow(s)
        .overflow_hidden()
}

impl AdminView {
    fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let k = native_colors(cx);
        let data = self.current();
        // What the page lists, as the other rows' counts do.
        let subscriptions = data
            .map(|d| d.clis.iter().filter(|c| c.available).count() as u32)
            .unwrap_or(0);
        // One person uses the server: 团队约定 is in 设置 › 我的约定 (盯 4.12).
        let team_memory = match &self.memory {
            Some(mem) => !mem.read(cx).folded(),
            None => self.sidebar_snap.team_memory,
        };
        let members = self.sidebar_snap.active_members;
        let icon = |s: Sym, on: bool| {
            sym_icon(s, SymSize::SIDEBAR, if on { k.label } else { k.secondary })
        };
        // A count pill is neutral (§1.8); what needs attention is said on the page it opens.
        // Someone who may not open 团队管理 sees no counts either.
        let owner = self.owner;
        // The pages that work: selected when open.
        let current_page = self.page;
        // On the selected row the pill keeps its shape against the row's own fill.
        let count = |n: u32, target: accounts::Page| -> gpui::AnyElement {
            crate::ui::native::CountPill::new(n)
                .on_fill(owner && current_page == target)
                .into_any_element()
        };
        let live_page = |id: &'static str,
                         label: &'static str,
                         s: Sym,
                         target: accounts::Page,
                         trailing: Option<gpui::AnyElement>| {
            // Someone who may not open 团队管理 gets no page: the rows are drawn muted, with
            // nothing selected and nothing to click.
            let on = owner && current_page == target;
            let view = cx.entity();
            let row = SidebarRow::new(id, label).leading(icon(s, on));
            let row = if owner {
                row.selected(on).on_click(move |_, window, cx| {
                    view.update(cx, |v, cx| v.open_page(target, window, cx))
                })
            } else {
                row.quiet(true)
            };
            match trailing {
                Some(el) => row.trailing_element(el),
                None => row,
            }
        };
        let on_overview = self.page == accounts::Page::Overview;
        let view = cx.entity();
        let machines: Vec<gpui::AnyElement> = self
            .machines
            .iter()
            .flatten()
            .map(|x| {
                // A computer's page is its own row: nothing under it to choose between.
                let open = on_overview && self.selected.as_deref() == Some(x.id.as_str());
                let id = x.id.clone();
                let view = view.clone();
                let mut row = SidebarRow::new(
                    SharedString::from(format!("machine-{}", x.id)),
                    x.name.clone(),
                )
                .leading(icon(
                    crate::views::settings::machines::machine_glyph(x),
                    open,
                ))
                .selected(open)
                .on_click(move |_, _, cx| {
                    let id = id.clone();
                    view.update(cx, |v, cx| {
                        v.select_machine(id, cx);
                        v.show_page(accounts::Page::Overview, cx)
                    })
                });
                if !x.connected {
                    // The state in a word, never a bare dot (§2.12); an online computer
                    // needs none.
                    row = row.trailing(m::MACHINE_OFFLINE);
                }
                row.into_any_element()
            })
            .collect();
        let me = self.sidebar_snap.me.clone();
        let my_role = self.sidebar_snap.role.filter(|_| !self.sidebar_snap.solo);
        sidebar_panel(t::SIDEBAR_WIDTH, cx)
            // Flat on the window: the content panel carries the edge.
            .border_r(gpui::Pixels::ZERO)
            .bg(k.admin_window())
            .child(
                // The traffic lights' row; dragging it moves the window.
                // Off the Mac the caption strip above holds the window
                // buttons: only the header's top margin is left here.
                div()
                    .id("admin-lights")
                    .flex_none()
                    .h(if crate::ui::native::window_chrome::drawn() {
                        crate::ui::native::tokens::space::S12
                    } else {
                        height::TOOLBAR
                    })
                    .w_full()
                    .on_mouse_down(MouseButton::Left, |e, window, _| {
                        if e.click_count >= 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    }),
            )
            .child(self.header(cx))
            .child(
                div()
                    .id("admin-nav")
                    .flex_1()
                    .min_h(gpui::Pixels::ZERO)
                    .overflow_y_scroll()
                    .track_scroll(&self.nav_scroll)
                    // Padding, not the first label's margin: a scroll area measures its content
                    // from the first child's top, so a margin there would be cut from the end.
                    .pt(t::NAV_GROUP_TOP)
                    .pb(t::NAV_END_PAD)
                    .flex()
                    .flex_col()
                    .child(
                        // A group label stands over its rows' icons.
                        group_label(m::NAV_TEAM, cx)
                            .pl(space::S16)
                            .h(t::NAV_GROUP_HEIGHT),
                    )
                    .child(live_page(
                        "nav-home",
                        m::NAV_HOME,
                        Sym::Grid,
                        accounts::Page::Home,
                        None,
                    ))
                    .child(live_page(
                        "nav-members",
                        m::NAV_MEMBERS,
                        Sym::Members,
                        accounts::Page::Members,
                        (owner && members > 0).then(|| count(members, accounts::Page::Members)),
                    ))
                    .child(live_page(
                        "nav-usage",
                        m::NAV_USAGE,
                        Sym::BarChart,
                        accounts::Page::Usage,
                        None,
                    ))
                    .child(live_page(
                        "nav-activity",
                        m::NAV_ACTIVITY,
                        Sym::List,
                        accounts::Page::Activity,
                        None,
                    ))
                    .child(
                        group_label(m::NAV_MACHINES, cx)
                            .pl(space::S16)
                            .h(t::NAV_GROUP_HEIGHT)
                            .mt(t::NAV_GROUP_TOP),
                    )
                    .child(live_page(
                        "nav-machines",
                        m::NAV_ALL_MACHINES,
                        Sym::Computer,
                        accounts::Page::Machines,
                        self.machines
                            .as_ref()
                            .map(|l| count(l.len() as u32, accounts::Page::Machines)),
                    ))
                    .children(machines)
                    .child(
                        group_label(m::NAV_ACCOUNTS, cx)
                            .pl(space::S16)
                            .h(t::NAV_GROUP_HEIGHT)
                            .mt(t::NAV_GROUP_TOP),
                    )
                    .child(live_page(
                        "nav-subs",
                        m::NAV_SUBSCRIPTIONS,
                        Sym::Account,
                        accounts::Page::Accounts,
                        (owner && subscriptions > 0)
                            .then(|| count(subscriptions, accounts::Page::Accounts)),
                    ))
                    .child(live_page(
                        "nav-keys",
                        m::NAV_KEYS,
                        Sym::Key,
                        accounts::Page::Keys,
                        self.loaded_secrets()
                            .map(|s| s.secrets.len() as u32)
                            .filter(|n| *n > 0)
                            .map(|n| count(n, accounts::Page::Keys)),
                    ))
                    .child(
                        group_label(m::NAV_SETTINGS, cx)
                            .pl(space::S16)
                            .h(t::NAV_GROUP_HEIGHT)
                            .mt(t::NAV_GROUP_TOP),
                    )
                    .child(live_page(
                        "nav-ai",
                        m::NAV_AI,
                        Sym::AiMember,
                        accounts::Page::Ai,
                        None,
                    ))
                    .child(live_page(
                        "nav-rules",
                        m::NAV_RULES,
                        Sym::Checklist,
                        accounts::Page::Rules,
                        None,
                    ))
                    .when(team_memory, |d| {
                        d.child(live_page(
                            "nav-memory",
                            m::NAV_MEMORY,
                            Sym::Book,
                            accounts::Page::Memory,
                            None,
                        ))
                    }),
            )
            .children(me.map(|me| {
                let footer = SidebarFooter::new(
                    "admin-me",
                    MemberAvatar::new(Some(&me), crate::ui::native::tokens::avatar::SM),
                    me.name.clone(),
                );
                // My 身份; one person alone has none to show (design-roles 3.10).
                match my_role {
                    Some(role) => footer.detail(team::role_word(role), cx),
                    None => footer,
                }
            }))
    }

    /// The window's name card at the top of the sidebar.
    fn header(&self, cx: &App) -> impl IntoElement {
        let k = native_colors(cx);
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(space::S12)
            .p(space::S8)
            .rounded(radius::CONTAINER)
            .bg(k.sheet)
            .border_1()
            .border_color(k.separator)
            .child(
                div()
                    .flex_none()
                    .size(t::MACHINE_TILE)
                    .rounded(radius::CONTROL)
                    .bg(k.primary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(sym_icon(Sym::Shield, SymSize::INLINE, k.on_primary)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(gpui::Pixels::ZERO)
                    .flex()
                    .flex_col()
                    .child(TruncText::new(m::HEADER_TITLE).n_headline())
                    // One person alone sees no 身份 (design-roles 3.10).
                    .when(!crate::views::settings::solo(&self.services), |d| {
                        d.child(
                            TruncText::new(m::HEADER_DESC)
                                .n_footnote()
                                .text_color(k.secondary),
                        )
                    }),
            )
    }

    fn toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let k = native_colors(cx);
        let active = crate::ui::native::emphasized(window);
        let machine_name = self
            .machine()
            .map(|x| x.name.clone())
            .or_else(|| self.current().map(|d| d.machine.name.clone()));
        let overview = self.page == accounts::Page::Overview;
        let subtitle = match self.page {
            // Someone who may not open 团队管理 is told nothing about the team here.
            _ if !self.owner => String::new(),
            accounts::Page::Overview => match self.current() {
                Some(d) => match d.sampled_at {
                    Some(at) => fill(m::SAMPLED_AT, &[("time", &clock(at))]),
                    None => m::WAITING_FIRST.to_string(),
                },
                None => String::new(),
            },
            accounts::Page::Accounts => fill(
                m::ACCOUNTS_SUB,
                &[("machine", machine_name.as_deref().unwrap_or_default())],
            ),
            accounts::Page::Keys => {
                let sub = fill(
                    m::KEYS_SUB,
                    &[("machine", machine_name.as_deref().unwrap_or_default())],
                );
                match self.loaded_secrets() {
                    Some(s) => {
                        let n = s.secrets.len().to_string();
                        format!("{sub} · {}", fill(m::KEYS_COUNT, &[("n", &n)]))
                    }
                    None => sub,
                }
            }
            accounts::Page::Members => self.team_subtitle(),
            accounts::Page::Home => self.home_subtitle(),
            accounts::Page::Machines => m::FLEET_SUB.to_string(),
            accounts::Page::Ai => m::AI_SUB.to_string(),
            accounts::Page::Rules => m::RULES_SUB.to_string(),
            accounts::Page::Memory => m::MEMORY_SUB.to_string(),
            accounts::Page::Activity => m::ACTIVITY_SUB.to_string(),
            accounts::Page::Usage => m::USAGE_PAGE_SUB.to_string(),
        };
        let page_title = match self.page {
            // No page opens for someone who may not open 团队管理: the window's own name.
            _ if !self.owner => m::HEADER_TITLE,
            accounts::Page::Overview => m::TITLE,
            accounts::Page::Accounts => m::ACCOUNTS_TITLE,
            accounts::Page::Keys => m::KEYS_TITLE,
            accounts::Page::Members => m::MEMBERS_TITLE,
            accounts::Page::Home => m::NAV_HOME,
            accounts::Page::Machines => m::FLEET_TITLE,
            accounts::Page::Ai => m::AI_TITLE,
            accounts::Page::Rules => m::RULES_TITLE,
            accounts::Page::Memory => m::MEMORY_TITLE,
            accounts::Page::Activity => m::ACTIVITY_TITLE,
            accounts::Page::Usage => m::USAGE_PAGE_TITLE,
        };
        let view = cx.entity();
        let range = Segmented::new(
            "admin-range",
            Range::ALL.map(|r| Segment::Label(r.label().into())),
        )
        .selected(self.range.index())
        .disabled(!self.owner || self.selected.is_none())
        .on_change(move |ix, _, cx| {
            let r = Range::ALL[ix.min(2)];
            view.update(cx, |v, cx| v.set_range(r, cx));
        });
        let view = cx.entity();
        let busy = self.load == Load::Busy;
        let refresh = crate::ui::native::buttons::icon_button_outline(
            "admin-refresh",
            Sym::Refresh,
            m::REFRESH,
            crate::ui::native::IconSize::Regular,
            cx,
        )
        .loading(busy)
        .disabled(!self.owner || self.selected.is_none())
        .on_click(move |_, _, cx| view.update(cx, |v, cx| v.retry(cx)));
        // Scrolled content passes under the header: a line marks the edge, only then.
        let scrolled = self.scroll.offset().y < gpui::Pixels::ZERO;
        div()
            .id("admin-toolbar")
            .flex_none()
            .relative()
            .when(scrolled, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(crate::ui::native::tokens::metrics::HAIRLINE)
                        .bg(k.separator),
                )
            })
            .px(space::S32)
            .pt(t::HEADER_PAD_TOP)
            // The body starts one hairline lower, see `body`.
            .pb(t::HEADER_PAD_BOTTOM - crate::ui::native::tokens::metrics::HAIRLINE)
            .flex()
            .items_end()
            .gap(space::S12)
            .on_mouse_down(MouseButton::Left, |e, window, _| {
                if e.click_count >= 2 {
                    window.titlebar_double_click();
                } else {
                    window.start_window_move();
                }
            })
            .child(
                div()
                    .flex_1()
                    .min_w(gpui::Pixels::ZERO)
                    .flex()
                    .flex_col()
                    .when(overview, |d| {
                        d.child(
                            div()
                                .mb(space::S6)
                                .flex()
                                .items_center()
                                .gap(space::S6)
                                .n_footnote()
                                .text_color(k.secondary)
                                .child(m::PATH_MACHINES)
                                .children(machine_name.map(|n| {
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(space::S6)
                                        .child(sym_icon(
                                            Sym::ChevronRight,
                                            SymSize::INLINE_SMALL,
                                            k.tertiary,
                                        ))
                                        .child(n)
                                })),
                        )
                    })
                    .child(
                        div()
                            .n_style(crate::ui::native::tokens::text::HERO)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if active { k.label } else { k.secondary })
                            .child(page_title),
                    )
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            TruncText::new(subtitle)
                                .mt(space::S4)
                                .n_body()
                                .n_figures()
                                .text_color(k.secondary),
                        )
                    }),
            )
            // The page's controls: one height (h32), one center line, one gap (§2.2).
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .when(overview, |d| d.child(range))
                    .when(
                        matches!(self.page, accounts::Page::Usage | accounts::Page::Home),
                        |d| d.child(self.usage_range_control(cx)),
                    )
                    // Someone who may not open 团队管理 gets no team actions and no refresh.
                    .when(self.page == accounts::Page::Members && self.owner, |d| {
                        d.child(self.team_actions(cx))
                    })
                    .when(self.page == accounts::Page::Machines && self.owner, |d| {
                        d.children(self.use_this_action(cx))
                    })
                    .when(self.page == accounts::Page::Keys && self.owner, |d| {
                        d.children(self.keys_action(cx))
                    })
                    .when(self.owner, |d| d.child(refresh)),
            )
    }

    fn body(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pad = div()
            .w_full()
            .px(space::S32)
            // Room for the first card's ring: the scroll area clips at its top edge.
            .pt(crate::ui::native::tokens::metrics::HAIRLINE)
            .pb(t::BODY_PAD_BOTTOM)
            .flex()
            .flex_col()
            .gap(space::S16);
        if !self.owner {
            return pad
                // The whole panel: the Empty centers in it (§2.13).
                .h_full()
                .child(
                    Empty::new(Sym::Lock, m::NOT_OWNER)
                        .description(m::NOT_OWNER_DESC)
                        .action(
                            push_button(
                                "admin-not-owner-close",
                                m::NOT_OWNER_CLOSE,
                                PushStyle::Outline,
                                PushSize::Small,
                                cx,
                            )
                            .on_click(|_, window, _| window.remove_window()),
                        )
                        .wide(),
                )
                .into_any_element();
        }
        let failed = match &self.load {
            Load::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let retry = |cx: &mut Context<Self>| {
            let view = cx.entity();
            push_button(
                "admin-retry",
                m::RETRY,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .on_click(move |_, _, cx| view.update(cx, |v, cx| v.retry(cx)))
        };
        if let Some(list) = &self.machines
            && list.is_empty()
        {
            let services = self.services.clone();
            return pad
                .h_full()
                .child(
                    Empty::new(Sym::Server, m::NO_MACHINES)
                        .description(m::NO_MACHINES_DESC)
                        .action(
                            push_button(
                                "admin-open-settings",
                                m::OPEN_SETTINGS,
                                PushStyle::Default,
                                PushSize::Small,
                                cx,
                            )
                            .on_click(move |_, _, cx| {
                                crate::views::settings::open_page(
                                    services.clone(),
                                    crate::views::settings::Page::Machines,
                                    cx,
                                )
                            }),
                        )
                        .wide(),
                )
                .into_any_element();
        }
        // Pages that do not need the machine's numbers.
        match self.page {
            // Settings panes bring their own 24 inset: 8 more lines them up with the toolbar.
            accounts::Page::Members => {
                return pad.child(self.team_page(window, cx)).into_any_element();
            }
            accounts::Page::Home => {
                return pad.child(self.home_page(window, cx)).into_any_element();
            }
            accounts::Page::Rules => {
                return div()
                    .w_full()
                    .px(space::S8)
                    .children(self.rules.clone())
                    .into_any_element();
            }
            accounts::Page::Memory => {
                return div()
                    .w_full()
                    .px(space::S8)
                    .children(self.memory.clone())
                    .into_any_element();
            }
            accounts::Page::Ai => {
                return pad
                    .children(self.ai.clone())
                    .children(self.models.clone())
                    .into_any_element();
            }
            accounts::Page::Activity => {
                return pad.child(self.activity_page(window, cx)).into_any_element();
            }
            accounts::Page::Usage => {
                return pad.child(self.usage_page(window, cx)).into_any_element();
            }
            accounts::Page::Machines => {
                return pad
                    .child(self.machines_page(now_ms(), window, cx))
                    .into_any_element();
            }
            _ => {}
        }
        let Some(d) = self.current().cloned() else {
            // Nothing to show yet: the error in place of the page, or the page's skeleton.
            return match failed {
                Some(e) => pad
                    .child(
                        Alert::new(Sym::Failed, m::ERROR_TITLE)
                            .on_surface()
                            .tone(AlertTone::Destructive)
                            .description(e)
                            .action(retry(cx)),
                    )
                    .into_any_element(),
                None => pad.child(overview::page_skeleton(cx)).into_any_element(),
            };
        };
        let now = now_ms();
        let mut top: Vec<gpui::AnyElement> = vec![];
        if let Some(e) = failed {
            top.push(
                Alert::new(Sym::Failed, m::ERROR_TITLE)
                    .on_surface()
                    .tone(AlertTone::Destructive)
                    .description(e)
                    .action(retry(cx))
                    .into_any_element(),
            );
        }
        if !d.machine.connected
            && let Some(at) = d.machine.last_heartbeat_at
        {
            top.push(
                Alert::new(Sym::Offline, m::OFFLINE_TITLE)
                    .on_surface()
                    .tone(AlertTone::Warning)
                    .description(fill(
                        m::OFFLINE_DESC,
                        &[("ago", &model::ago(now.saturating_sub(at)))],
                    ))
                    .into_any_element(),
            );
        } else if d.machine.connected && d.sampled_at.is_none() {
            top.push(
                Alert::new(Sym::Info, m::NO_METRICS_TITLE)
                    .on_surface()
                    .tone(AlertTone::Neutral)
                    .description(m::NO_METRICS_DESC)
                    .into_any_element(),
            );
        }
        match self.page {
            accounts::Page::Accounts => {
                return pad
                    .children(top)
                    .child(self.accounts_page(now, window, cx))
                    .into_any_element();
            }
            accounts::Page::Keys => {
                return pad
                    .children(top)
                    .child(self.keys_page(now, window, cx))
                    .into_any_element();
            }
            _ => {}
        }
        let names = |id: &str| self.member_name(id);
        let provider = self.services.provider.clone();
        let member = move |id: &str| provider.member(id);
        pad.children(top)
            .child(overview::page(
                &d,
                self.range,
                self.sort,
                now,
                &names,
                &member,
                &clock_short,
                cx.entity(),
                window,
                cx,
            ))
            .into_any_element()
    }
}

/// An 8 pt state dot that sits next to its words (never alone, §2.12).
fn dot(color: gpui::Hsla) -> gpui::Div {
    div().flex_none().size(t::SWATCH).rounded_full().bg(color)
}

#[cfg(test)]
mod lazy_tests {
    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    #[gpui::test]
    fn admin_view_lazily_builds_subpanes_only_when_visited(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn crate::data::ChatProvider> = crate::fake::v2::V2Samples::new();
        let keep = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = keep.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| AdminView::new(services, window, cx));
                    *slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("admin window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = keep.borrow().clone().expect("admin view");
        view.read_with(cx, |v, _| {
            assert_eq!(
                v.has_lazy_panes(),
                (false, false, false, false),
                "Home tab opens without building Rules, Memory, AiService, or WorkerModels panes"
            );
            assert!(
                !v.acct.has_inputs() && !v.usage.has_input() && !v.team.has_input(),
                "Home tab opens without building Accounts/Keys/Usage/Members InputState entities"
            );
        });
        for (page, expected) in [
            (accounts::Page::Rules, (true, false, false, false)),
            (accounts::Page::Memory, (true, true, false, false)),
            (accounts::Page::Ai, (true, true, true, true)),
        ] {
            cx.update(|window, cx| view.update(cx, |v, cx| v.open_page(page, window, cx)));
            cx.run_until_parked();
            view.read_with(cx, |v, _| {
                assert_eq!(
                    v.has_lazy_panes(),
                    expected,
                    "visiting {page:?} builds only needed pane"
                );
                assert!(
                    !v.acct.has_inputs() && !v.usage.has_input() && !v.team.has_input(),
                    "visiting {page:?} still keeps other pages' InputState entities unbuilt"
                );
            });
        }
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_page(accounts::Page::Members, window, cx))
        });
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(v.team.has_input());
            assert!(!v.acct.has_inputs() && !v.usage.has_input());
        });
        cx.update(|window, cx| {
            view.update(cx, |v, cx| v.open_page(accounts::Page::Usage, window, cx))
        });
        cx.run_until_parked();
        view.read_with(cx, |v, _| {
            assert!(v.usage.has_input());
            assert!(!v.acct.has_inputs());
        });
    }
}
