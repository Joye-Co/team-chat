//! The settings window (⌘, and App menu › 设置…; NATIVE.md §8): toolbar tabs
//! in the Mail Settings style over one pane of grouped forms. The window is
//! 640 wide, its height follows the pane, its title is the pane name and it
//! reopens on the pane shown last. Changes apply at once; there is no Save.
//! One window at a time: opening it again brings the open one to the front.
//!
//! Panes read snapshots from the provider and start requests that answer
//! through a [`crate::data::AdminReply`], awaited off the UI thread.

mod account;
mod account_phone;
pub mod ai_service;
pub mod appearance;
pub(crate) mod bot_quick;
pub(crate) mod general;
pub mod login_item;
pub(crate) mod machine_actions;
pub(crate) mod machines;
pub(crate) mod members;
pub mod worker_models;
// pages track: the 成员 page reuses the invite and add-member forms.
pub(crate) use members::{open_add_bot, open_invite};
mod notifications;
pub mod prefs;
pub mod selftest;
mod shortcuts;
pub use shortcuts::{apply_saved as apply_saved_shortcuts, bump_keymap_gen};
pub(crate) mod widgets;
pub(crate) mod window_fit;

use std::rc::Rc;

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, Global, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, StatefulInteractiveElement as _, Styled,
    Subscription, TitlebarOptions, Window, WindowBounds, WindowOptions, canvas, div, px, size,
};
use gpui_component::button::Button;

use crate::{
    app::Services,
    copy::settings as s,
    data::{MemberLevel, SessionState, TeamRole},
    theme,
    ui::{
        Sym,
        native::{NativeType as _, emphasized, native_colors},
    },
};

pub use account::AccountPage;
pub use appearance::AppearancePage;
pub use general::GeneralPage;
pub use machines::MachinesPage;
pub use members::MembersPage;
pub use notifications::NotificationsPage;
pub use shortcuts::ShortcutsPage;

/// The panes, in toolbar order (§8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    General,
    Account,
    Notifications,
    Members,
    /// 团队约定 (沉淀, team scope).
    Memory,
    /// 我的偏好 (沉淀, my own scope); 我的约定 when one person uses the server.
    Mine,
    Machines,
    Appearance,
    Shortcuts,
}

impl Page {
    pub const ALL: [Page; 9] = [
        Page::General,
        Page::Account,
        Page::Notifications,
        Page::Members,
        Page::Memory,
        Page::Mine,
        Page::Machines,
        Page::Appearance,
        Page::Shortcuts,
    ];

    /// The pane name: the tab label and the window title. [`SettingsView::title_of`]
    /// says 我的约定 for [`Page::Mine`] when one person uses the server.
    pub fn title(self) -> &'static str {
        match self {
            Page::General => s::PANE_GENERAL,
            Page::Account => s::PANE_ACCOUNT,
            Page::Notifications => s::PANE_NOTIFICATIONS,
            Page::Members => s::PANE_MEMBERS,
            Page::Memory => crate::copy::memory::TEAM_TITLE,
            Page::Mine => crate::copy::memory::PERSON_TITLE,
            Page::Machines => s::PANE_MACHINES,
            Page::Appearance => s::PANE_APPEARANCE,
            Page::Shortcuts => s::PANE_SHORTCUTS,
        }
    }

    /// The tab symbol (§6 Settings tabs).
    pub fn symbol(self) -> Sym {
        match self {
            Page::General => Sym::General,
            Page::Account => Sym::Account,
            Page::Notifications => Sym::Bell,
            Page::Members => Sym::Members,
            Page::Memory | Page::Mine => Sym::Book,
            // desktopcomputer: its ink fills the 18 box; macmini is 22 × 10
            // (2.19, C1-09).
            Page::Machines => Sym::Computer,
            Page::Appearance => Sym::Appearance,
            Page::Shortcuts => Sym::Shortcuts,
        }
    }

    /// Short name for self-tests, screenshots and the saved last pane.
    pub fn slug(self) -> &'static str {
        match self {
            Page::General => "general",
            Page::Account => "account",
            Page::Notifications => "notifications",
            Page::Members => "members",
            Page::Memory => "memory",
            Page::Mine => "mine",
            Page::Machines => "machines",
            Page::Appearance => "appearance",
            Page::Shortcuts => "shortcuts",
        }
    }

    fn tab_id(self) -> &'static str {
        match self {
            Page::General => "settings-page-general",
            Page::Account => "settings-page-account",
            Page::Notifications => "settings-page-notifications",
            Page::Members => "settings-page-members",
            Page::Memory => "settings-page-memory",
            Page::Mine => "settings-page-mine",
            Page::Machines => "settings-page-machines",
            Page::Appearance => "settings-page-appearance",
            Page::Shortcuts => "settings-page-shortcuts",
        }
    }

    fn pane_id(self) -> &'static str {
        match self {
            Page::General => "settings-pane-general",
            Page::Account => "settings-pane-account",
            Page::Notifications => "settings-pane-notifications",
            Page::Members => "settings-pane-members",
            Page::Memory => "settings-pane-memory",
            Page::Mine => "settings-pane-mine",
            Page::Machines => "settings-pane-machines",
            Page::Appearance => "settings-pane-appearance",
            Page::Shortcuts => "settings-pane-shortcuts",
        }
    }

    /// The tabs of the settings window: my own preferences, and 电脑, where every member adds
    /// their own computers (design-roles 3.9). 成员 (with 默认规则) and 团队约定 live in 团队管理
    /// (`views::admin`); their panes stay here for the self-tests.
    pub const TABS: [Page; 7] = [
        Page::General,
        Page::Account,
        Page::Notifications,
        Page::Mine,
        Page::Machines,
        Page::Appearance,
        Page::Shortcuts,
    ];

    /// The pane belongs to 团队管理, not to the settings window.
    pub fn in_admin(self) -> bool {
        !Self::TABS.contains(&self)
    }

    pub fn from_slug(slug: &str) -> Option<Page> {
        Page::ALL.into_iter().find(|p| p.slug() == slug)
    }
}

/// True when I am signed in as a 管理员 or a 所有者 (the admin actions show). The name stays
/// from before roles: the wire level `owner` is both (design-roles 3.9).
pub fn i_am_owner(services: &Services) -> bool {
    matches!(
        services.provider.session(),
        SessionState::SignedIn { me, .. } if me.level == MemberLevel::Owner
    )
}

/// My member id, `None` when signed out.
pub fn my_id(services: &Services) -> Option<String> {
    match services.provider.session() {
        SessionState::SignedIn { me, .. } => Some(me.id),
        _ => None,
    }
}

/// My 身份, `None` when signed out.
pub fn my_role(services: &Services) -> Option<TeamRole> {
    let SessionState::SignedIn { me, .. } = services.provider.session() else {
        return None;
    };
    // The directory has the newest copy of me, mark included.
    let all = services.provider.members();
    let me = all.iter().find(|m| m.id == me.id).cloned().unwrap_or(me);
    Some(TeamRole::of(&me, &all))
}

/// True when I am the team's 所有者: I change 身份 and stop 管理员 and 所有者.
pub fn i_am_team_owner(services: &Services) -> bool {
    my_role(services) == Some(TeamRole::Owner)
}

/// One person uses this team: exactly one active human member. Then nothing about 身份 (and,
/// for the computers, nothing about 团队 or 我的) shows (design-roles 3.9, 3.10).
pub fn solo(services: &Services) -> bool {
    solo_in(&services.provider.members())
}

pub fn solo_in(members: &[crate::data::Member]) -> bool {
    members
        .iter()
        .filter(|m| !m.deactivated && !m.is_bot())
        .count()
        == 1
}

/// The word of a 身份: 所有者, 管理员 or 普通成员.
pub fn role_text(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Owner => s::ROLE_TEAM_OWNER,
        TeamRole::Admin => s::LEVEL_OWNER,
        TeamRole::Member => s::LEVEL_MEMBER,
    }
}

/// The 「设为…」 item of a 身份.
pub fn set_role_text(role: TeamRole) -> &'static str {
    match role {
        TeamRole::Owner => s::SET_ROLE_OWNER,
        TeamRole::Admin => s::SET_ROLE_ADMIN,
        TeamRole::Member => s::SET_ROLE_MEMBER,
    }
}

/// Runs `apply`, which changes `name`'s 身份 to `role`. Making someone a
/// 所有者 hands them power over everyone, so that one asks first.
pub fn ask_before_role(
    role: TeamRole,
    name: &str,
    apply: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    if role != TeamRole::Owner {
        return apply(window, cx);
    }
    let name = crate::ui::avatar::name_beside_avatar(name).to_string();
    crate::views::nav::dialogs::confirm_alert(
        "set-owner",
        crate::copy::fill(s::SET_OWNER_CONFIRM_TITLE, &[("name", &name)]),
        crate::copy::fill(s::SET_OWNER_CONFIRM_BODY, &[("name", &name)]),
        s::SET_OWNER_CONFIRM_OK,
        apply,
        window,
        cx,
    );
}

/// The 身份 a 所有者 can give `target` from its row (design-roles 3.9): the other two, and never
/// 所有者 to an AI member. Empty for myself, a deactivated member, or when I am not the 所有者.
pub fn roles_to_offer(
    target: &crate::data::Member,
    current: TeamRole,
    me: Option<&str>,
    i_am_team_owner: bool,
) -> Vec<TeamRole> {
    if !i_am_team_owner || target.deactivated || me == Some(target.id.as_str()) {
        return Vec::new();
    }
    [TeamRole::Owner, TeamRole::Admin, TeamRole::Member]
        .into_iter()
        .filter(|r| *r != current && !(target.is_bot() && *r == TeamRole::Owner))
        .collect()
}

/// True when I may stop (or bring back) `target`: a 管理员 handles 普通成员 and AI members at
/// 普通成员; a 管理员 or 所有者 target needs the 所有者 (design-roles 3.2).
pub fn may_deactivate(target_role: TeamRole, i_am_team_owner: bool) -> bool {
    i_am_team_owner || target_role == TeamRole::Member
}

/// True when a member's "⋯" menu has an item: an active AI member's own items, a 「设为…」, or
/// 停用 / 恢复. A deactivated AI member a 管理员 may not bring back has none, so no button.
pub fn has_member_menu(target: &crate::data::Member, offer: &[TeamRole], may_stop: bool) -> bool {
    may_stop || !offer.is_empty() || (target.is_bot() && !target.deactivated)
}

/// The text of a failed 身份 change: refused means only the 所有者 may do it.
pub fn role_error_text(e: crate::data::AdminError) -> &'static str {
    match e {
        crate::data::AdminError::Forbidden => s::ERR_OWNER_ONLY,
        e => widgets::error_text(e),
    }
}

/// The title row that holds the traffic lights and the window title.
const TITLE_BAND: gpui::Pixels = px(32.);
/// Toolbar tabs: symbol 18 pt over an 11 pt label, 56 pt tall (§8).
const TAB_HEIGHT: gpui::Pixels = px(56.);
const TAB_MIN_WIDTH: gpui::Pixels = px(60.);
const TAB_RADIUS: gpui::Pixels = px(8.);
const TAB_GAP: gpui::Pixels = px(2.);
/// Space under the tabs, above the hairline.
const TABS_BOTTOM: gpui::Pixels = px(6.);
/// The whole toolbar: title band, tabs and the hairline under them.
pub const TOOLBAR_HEIGHT: gpui::Pixels = px(32. + 56. + 6. + 1.);
/// The traffic lights' origin: their centers on the title band's middle.
const TRAFFIC_LIGHTS: (gpui::Pixels, gpui::Pixels) = (px(13.), px(10.));
/// Window width (§8) and the height range the pane may make it.
pub const WINDOW_WIDTH: gpui::Pixels = px(640.);
pub const MIN_HEIGHT: gpui::Pixels = px(240.);
pub const MAX_HEIGHT: gpui::Pixels = px(760.);

fn mine_tab_title(services: &Services) -> &'static str {
    let p = &services.provider;
    if p.connection() != crate::data::ConnectionState::Connecting
        && crate::views::memory::model::single_user(&p.members())
    {
        crate::copy::memory::MINE_TITLE
    } else {
        crate::copy::memory::PERSON_TITLE
    }
}

pub struct SettingsView {
    services: Services,
    page: Page,
    mine_title: &'static str,
    general: Option<Entity<GeneralPage>>,
    account: Option<Entity<AccountPage>>,
    notifications: Option<Entity<NotificationsPage>>,
    members: Option<Entity<MembersPage>>,
    memory: Option<Entity<crate::views::memory::MemoryBoard>>,
    /// 我的偏好, or 我的约定 when one person uses the server.
    mine: Option<Entity<crate::views::memory::MemoryBoard>>,
    machines: Option<Entity<MachinesPage>>,
    appearance: Option<Entity<AppearancePage>>,
    shortcuts: Option<Entity<ShortcutsPage>>,
    /// The pane scroll, so a scene can show the end of a long pane.
    scroll: gpui::ScrollHandle,
    /// The pane's own height, measured as it is laid out.
    fit: Rc<window_fit::Fit>,
    /// The window's own focus, on its root: a fresh window focuses it, so
    /// Tab goes through the `FocusNext` handler to the first control (it is
    /// not a tab stop itself).
    focus: gpui::FocusHandle,
    /// The pane whose name the window title shows, so the title is set when
    /// the pane changes, not on every frame.
    titled: Option<&'static str>,
    /// Set by [`Self::select`] so the next frame refreshes the newly selected pane.
    pending_refresh: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_at(services, last_page(), window, cx)
    }

    pub fn new_at(
        services: Services,
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let hub_sub = cx.subscribe(
            &services.hub,
            |this, _, changes: &crate::app::Changes, cx| {
                if changes.any(|c| {
                    matches!(
                        c,
                        crate::data::Change::Members
                            | crate::data::Change::Session
                            | crate::data::Change::Connection
                    )
                }) {
                    let next = mine_tab_title(&this.services);
                    if next != this.mine_title {
                        this.mine_title = next;
                        cx.notify();
                    }
                }
            },
        );
        let mut this = Self {
            mine_title: mine_tab_title(&services),
            services,
            page,
            general: None,
            account: None,
            notifications: None,
            members: None,
            memory: None,
            mine: None,
            machines: None,
            appearance: None,
            shortcuts: None,
            scroll: gpui::ScrollHandle::new(),
            fit: Rc::new(window_fit::Fit::default()),
            focus,
            titled: None,
            pending_refresh: false,
            _subscriptions: vec![
                hub_sub,
                theme::follow_system(window, cx),
                // Back in front: the login item may have changed in 系统设置.
                cx.observe_window_activation(window, |this, window, cx| {
                    if window.is_window_active() && this.page == Page::General {
                        login_item::refresh();
                        cx.notify();
                    }
                }),
            ],
        };
        window_fit::dim_window_buttons(window);
        window_fit::pin_content_to_top(window);
        window_fit::hide_until_fitted(window);
        this.show(page, window, cx);
        this
    }

    /// Lazily constructs `page` on first visit; returns `true` when just created.
    fn ensure_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let services = &self.services;
        match page {
            Page::General => {
                if self.general.is_none() {
                    self.general =
                        Some(cx.new(|cx| GeneralPage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Account => {
                if self.account.is_none() {
                    self.account =
                        Some(cx.new(|cx| AccountPage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Notifications => {
                if self.notifications.is_none() {
                    self.notifications =
                        Some(cx.new(|cx| NotificationsPage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Members => {
                if self.members.is_none() {
                    self.members =
                        Some(cx.new(|cx| MembersPage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Memory => {
                if self.memory.is_none() {
                    self.memory = Some(cx.new(|cx| {
                        crate::views::memory::MemoryBoard::new(
                            services.clone(),
                            crate::data::memory::MemoryScope::Team,
                            crate::views::memory::Host::Settings,
                            String::new(),
                            cx,
                        )
                    }));
                    return true;
                }
            }
            Page::Mine => {
                if self.mine.is_none() {
                    let mine = cx.new(|cx| {
                        crate::views::memory::MemoryBoard::new(
                            services.clone(),
                            crate::data::memory::MemoryScope::Person(
                                services.me().unwrap_or_default(),
                            ),
                            crate::views::memory::Host::Settings,
                            String::new(),
                            cx,
                        )
                    });
                    self._subscriptions
                        .push(cx.observe(&mine, |_, _, cx| cx.notify()));
                    self.mine = Some(mine);
                    return true;
                }
            }
            Page::Machines => {
                if self.machines.is_none() {
                    self.machines =
                        Some(cx.new(|cx| MachinesPage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Appearance => {
                if self.appearance.is_none() {
                    self.appearance =
                        Some(cx.new(|cx| AppearancePage::new(services.clone(), window, cx)));
                    return true;
                }
            }
            Page::Shortcuts => {
                if self.shortcuts.is_none() {
                    self.shortcuts = Some(cx.new(|cx| ShortcutsPage::new(window, cx)));
                    return true;
                }
            }
        }
        false
    }

    pub fn page(&self) -> Page {
        self.page
    }

    fn refresh_page(
        &mut self,
        page: Page,
        created: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match page {
            Page::General => {
                login_item::refresh();
            }
            Page::Machines => {
                if let Some(m) = &self.machines {
                    m.update(cx, |m, cx| m.refresh(cx));
                }
            }
            Page::Account => {
                if let Some(a) = &self.account {
                    a.update(cx, |a, cx| {
                        a.refresh_devices(cx);
                        a.refresh_email(cx);
                    });
                }
            }
            Page::Notifications => {
                if let Some(n) = &self.notifications {
                    n.update(cx, |n, cx| n.refresh(cx));
                }
            }
            Page::Members => {
                if let Some(m) = &self.members {
                    m.update(cx, |m, cx| m.refresh_rules(window, cx));
                }
            }
            Page::Memory if !created => {
                if let Some(m) = &self.memory {
                    m.update(cx, |m, cx| m.load(cx));
                }
            }
            Page::Mine if !created => {
                if let Some(m) = &self.mine {
                    m.update(cx, |m, cx| m.load(cx));
                }
            }
            _ => {}
        }
    }

    /// Shows `page`: the window title becomes its name and it is the pane
    /// the window opens on next time.
    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.titled.is_some() && page == self.page && !self.pending_refresh {
            return;
        }
        if page != self.page {
            self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        self.page = page;
        self.pending_refresh = false;
        let created = self.ensure_page(page, window, cx);
        let title = self.title_of(page, cx);
        window.set_window_title(title);
        self.titled = Some(title);
        prefs::update(|p| p.last_pane = Some(page.slug().to_string()));
        self.refresh_page(page, created, window, cx);
        cx.notify();
    }

    /// [`Self::show`] for callers without the window (the self-test walks
    /// every pane): the title and initial refresh follow on the next frame.
    pub fn select(&mut self, page: Page, cx: &mut Context<Self>) {
        if page != self.page {
            self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        }
        self.page = page;
        self.pending_refresh = true;
        cx.notify();
    }

    /// Scrolls the pane so that `y` from its top is at the top (self-tests).
    pub fn scroll_to_y(&self, y: gpui::Pixels) {
        self.scroll.set_offset(gpui::point(px(0.), -y));
    }

    /// Scrolls the pane to its end.
    pub fn scroll_to_end(&self) {
        self.scroll.scroll_to_bottom();
    }

    /// The pane's scroll (self-tests).
    pub fn scroll_handle(&self) -> gpui::ScrollHandle {
        self.scroll.clone()
    }

    pub fn general(&self) -> Option<&Entity<GeneralPage>> {
        self.general.as_ref()
    }

    pub fn account(&self) -> Option<&Entity<AccountPage>> {
        self.account.as_ref()
    }

    pub fn notifications(&self) -> Option<&Entity<NotificationsPage>> {
        self.notifications.as_ref()
    }

    pub fn members(&self) -> Option<&Entity<MembersPage>> {
        self.members.as_ref()
    }

    pub fn memory(&self) -> Option<&Entity<crate::views::memory::MemoryBoard>> {
        self.memory.as_ref()
    }

    /// 我的偏好 (我的约定 when one person uses the server).
    pub fn mine(&self) -> Option<&Entity<crate::views::memory::MemoryBoard>> {
        self.mine.as_ref()
    }

    pub fn machines(&self) -> Option<&Entity<MachinesPage>> {
        self.machines.as_ref()
    }

    /// The name of `page` as the tab and the window title say it.
    fn title_of(&self, page: Page, cx: &App) -> &'static str {
        match page {
            Page::Mine => match &self.mine {
                Some(mine) => mine.read(cx).title(),
                None => self.mine_title,
            },
            _ => page.title(),
        }
    }

    fn render_page(&self) -> gpui::AnyElement {
        let page = match self.page {
            Page::General => self.general.as_ref().map(|p| p.clone().into_any_element()),
            Page::Account => self.account.as_ref().map(|p| p.clone().into_any_element()),
            Page::Notifications => self
                .notifications
                .as_ref()
                .map(|p| p.clone().into_any_element()),
            Page::Members => self.members.as_ref().map(|p| p.clone().into_any_element()),
            Page::Memory => self.memory.as_ref().map(|p| p.clone().into_any_element()),
            Page::Mine => self.mine.as_ref().map(|p| p.clone().into_any_element()),
            Page::Machines => self.machines.as_ref().map(|p| p.clone().into_any_element()),
            Page::Appearance => self
                .appearance
                .as_ref()
                .map(|p| p.clone().into_any_element()),
            Page::Shortcuts => self
                .shortcuts
                .as_ref()
                .map(|p| p.clone().into_any_element()),
        };
        page.unwrap_or_else(|| div().into_any_element())
    }

    /// One toolbar tab (§8): a gpui-component button with the 18 pt symbol
    /// over the 11 pt label; the selected one has the `selection` fill and
    /// `accent_text` ink. No hover fill; pressed darkens.
    fn tab(&self, page: Page, window: &Window, cx: &mut Context<Self>) -> Button {
        crate::ui::native::toolbar_tab(
            gpui::SharedString::from(page.tab_id()),
            page.symbol(),
            self.title_of(page, cx),
            page == self.page,
            emphasized(window),
            cx,
        )
        .on_click(cx.listener(move |this, _, window, cx| this.show(page, window, cx)))
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.window_body(window, cx).into_any_element();
        crate::ui::native::window_chrome::framed_fixed(
            self.title_of(self.page, cx),
            body,
            window,
            cx,
        )
    }
}

impl SettingsView {
    /// The window's content, under the caption strip off the Mac.
    fn window_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let created = self.ensure_page(self.page, window, cx);
        if std::mem::take(&mut self.pending_refresh) || created {
            self.refresh_page(self.page, created, window, cx);
        }
        let k = native_colors(cx);
        let active = emphasized(window);
        // The self-test walks the panes without the window: keep the title.
        let title = self.title_of(self.page, cx);
        if self.titled != Some(title) {
            window.set_window_title(title);
            self.titled = Some(title);
        }
        let tabs: Vec<Button> = Page::TABS
            .into_iter()
            .map(|p| self.tab(p, window, cx))
            .collect();
        let fit = self.fit.clone();
        let handle = window.window_handle();
        // A pane taller than the window shows its scrollbar at rest, in the
        // page's side gutter: the cut at the bottom reads as a scroll (2.19).
        let page_bar = (self.fit.settled()
            && self.scroll.max_offset().y > crate::ui::native::tokens::space::S4)
            .then(|| {
                use gpui_component::scroll::{Scrollbar, ScrollbarMode};
                div()
                    .absolute()
                    .top_0()
                    .right_0()
                    .bottom_0()
                    .w(crate::ui::native::tokens::space::S12)
                    .child(Scrollbar::vertical(&self.scroll).mode(ScrollbarMode::Always))
            });
        // Nothing drawn has the focus (a closed sheet held it): the root
        // takes it back, so Tab still walks the pane.
        if window.focused(cx).is_none() {
            window.focus(&self.focus, cx);
        }
        div()
            .id("settings-root")
            .track_focus(&self.focus)
            // Tab and ⇧Tab walk the toolbar tabs and the pane's rows and
            // controls (E3), as in the main window.
            .on_action(|_: &crate::app::FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::app::FocusPrev, window, cx| window.focus_prev(cx))
            .size_full()
            .flex()
            .flex_col()
            .bg(k.window)
            .text_color(k.label)
            .n_body()
            .child(
                // The toolbar: the title band (traffic lights and title) and
                // the tabs; dragging it moves the window, as a title bar does.
                div()
                    .id("settings-toolbar")
                    .flex_none()
                    .w_full()
                    .flex()
                    .flex_col()
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count >= 2 {
                            window.titlebar_double_click();
                        } else {
                            window.start_window_move();
                        }
                    })
                    .child(
                        div()
                            .h(TITLE_BAND)
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .n_headline()
                                    .text_color(if active { k.label } else { k.secondary })
                                    .child(title),
                            ),
                    )
                    .child(
                        div()
                            .h(TAB_HEIGHT)
                            .w_full()
                            .flex()
                            .justify_center()
                            .gap(TAB_GAP)
                            .children(tabs),
                    )
                    .child(div().h(TABS_BOTTOM)),
            )
            .child(
                div()
                    .flex_none()
                    .h(crate::ui::native::tokens::layout::BORDER)
                    .w_full()
                    .bg(k.separator),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(
                        div()
                            .id("settings-page")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                div()
                                    .w_full()
                                    .relative()
                                    // A pane fades in when the tab changes, instead
                                    // of swapping in one frame. It does not rise: the
                                    // window's height already moves, and a second
                                    // motion under it read as a jitter.
                                    .child(crate::ui::motion::fade_in(
                                        gpui::ElementId::Name(self.page.pane_id().into()),
                                        crate::theme::motion::NORMAL,
                                        div().relative().w_full().child(self.render_page()),
                                        cx,
                                    ))
                                    // Measures the pane as laid out; the window then
                                    // takes its height (§8: height follows the pane).
                                    .child(
                                        canvas(
                                            move |bounds: Bounds<gpui::Pixels>, window, cx| {
                                                fit.measured(
                                                    TOOLBAR_HEIGHT + bounds.size.height,
                                                    handle,
                                                    window,
                                                    cx,
                                                );
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full(),
                                    ),
                            ),
                    )
                    .children(page_bar),
            )
    }
}

/// The pane the window opens on: the one shown last, else 通用.
fn last_page() -> Page {
    prefs::get()
        .last_pane
        .as_deref()
        .and_then(Page::from_slug)
        .filter(|p| !p.in_admin())
        .unwrap_or(Page::General)
}

/// The open settings window, so ⌘, does not open a second one.
#[derive(Default)]
struct SettingsWindow(Option<AnyWindowHandle>);

impl Global for SettingsWindow {}

/// Opens the settings window, or brings the open one to the front.
pub fn open(services: Services, cx: &mut App) {
    if let Some(handle) = cx.try_global::<SettingsWindow>().and_then(|w| w.0)
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    if let Ok((handle, _)) = open_window(services, last_page(), true, cx) {
        cx.set_global(SettingsWindow(Some(handle)));
    }
}

/// The sidebar's settings entry: opens the settings window, or closes it
/// when it is open and in plain sight (a second click on the same button
/// closes it). One that another window covers comes to the front instead:
/// the click that reaches the entry raises the main window over it, and
/// closing a window nobody can see read as the entry doing nothing.
pub fn toggle(services: Services, cx: &mut App) {
    // After the action: it runs inside the main window's update, whose
    // bounds `covered` cannot read until then.
    cx.defer(move |cx| toggle_now(services, cx));
}

fn toggle_now(services: Services, cx: &mut App) {
    if let Some(handle) = cx.try_global::<SettingsWindow>().and_then(|w| w.0)
        && !covered(handle, cx)
        && handle
            .update(cx, |_, window, _| window.remove_window())
            .is_ok()
    {
        cx.set_global(SettingsWindow(None));
        return;
    }
    open(services, cx);
}

/// Whether a window above `handle` overlaps it (front to back order from the
/// platform; `false` where the platform cannot tell).
fn covered(handle: AnyWindowHandle, cx: &mut App) -> bool {
    let Some(stack) = cx.window_stack() else {
        return false;
    };
    let Ok(mine) = handle.update(cx, |_, window, _| window.bounds()) else {
        return false;
    };
    stack
        .into_iter()
        .take_while(|w| *w != handle)
        .filter_map(|w| w.update(cx, |_, window, _| window.bounds()).ok())
        .any(|b| b.intersects(&mine))
}

/// v12/fx-overlays: opens the settings window at `page` (the app menu's
/// 检查更新… opens 通用), or brings the open one to the front.
pub fn open_page(services: Services, page: Page, cx: &mut App) {
    // 成员, 团队约定 and 机器 moved to 团队管理.
    // Members other than owners have the read-only 成员 page in the main window.
    let page = if page.in_admin() && !i_am_owner(&services) {
        Page::General
    } else {
        page
    };
    if page.in_admin() {
        let target = match page {
            Page::Memory => crate::views::admin::AdminPage::Memory,
            Page::Machines => crate::views::admin::AdminPage::Machines,
            _ => crate::views::admin::AdminPage::Members,
        };
        return crate::views::admin::open_at(services, target, cx);
    }
    if let Some(handle) = cx.try_global::<SettingsWindow>().and_then(|w| w.0)
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    if let Ok((handle, _)) = open_window(services, page, true, cx) {
        cx.set_global(SettingsWindow(Some(handle)));
    }
}

/// The size the window opens at; it then takes the pane's height.
pub const WINDOW_SIZE: gpui::Size<gpui::Pixels> = gpui::Size {
    width: WINDOW_WIDTH,
    height: px(480.),
};

/// Opens a settings window at `page`. Self-tests pass `focus: false`.
pub fn open_window(
    services: Services,
    page: Page,
    focus: bool,
    cx: &mut App,
) -> Result<(AnyWindowHandle, Entity<SettingsView>), String> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            WINDOW_SIZE,
            cx,
        ))),
        window_min_size: Some(size(WINDOW_WIDTH, MIN_HEIGHT)),
        titlebar: Some(TitlebarOptions {
            title: Some(page.title().into()),
            appears_transparent: true,
            traffic_light_position: Some(gpui::point(TRAFFIC_LIGHTS.0, TRAFFIC_LIGHTS.1)),
        }),
        window_background: gpui::WindowBackgroundAppearance::Opaque,
        // §8: minimize and zoom dimmed; the pane sets the height.
        is_resizable: false,
        is_minimizable: false,
        focus,
        show: true,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| SettingsView::new_at(services, page, window, cx))
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    fn member(kind: crate::data::MemberKind, deactivated: bool) -> crate::data::Member {
        crate::data::Member {
            id: "m-1".into(),
            name: "Scout".into(),
            kind,
            level: crate::data::MemberLevel::Owner,
            role: None,
            avatar_url: None,
            deactivated,
            online: false,
            character: None,
            team_owner: false,
            owner_id: None,
            deleted: false,
        }
    }

    /// No "⋯" for a deactivated AI 管理员 that a 管理员 (not the 所有者) sees: nothing to pick.
    #[test]
    fn member_menu_only_when_it_has_items() {
        use crate::data::MemberKind::{Bot, Human};
        let off_bot = member(Bot, true);
        let may_stop = may_deactivate(TeamRole::Admin, false);
        let offer = roles_to_offer(&off_bot, TeamRole::Admin, Some("me"), false);
        assert!(!has_member_menu(&off_bot, &offer, may_stop));
        assert!(
            has_member_menu(&off_bot, &[], true),
            "the 所有者 can bring it back"
        );
        assert!(
            has_member_menu(&member(Bot, false), &[], false),
            "an active AI member"
        );
        assert!(!has_member_menu(&member(Human, false), &[], false));
        assert!(has_member_menu(
            &member(Human, false),
            &[TeamRole::Member],
            false
        ));
    }

    /// Tab walks the Settings window (E3): the root holds the focus in a
    /// fresh window, Tab moves it to a control, and ⇧Tab moves it on.
    #[gpui::test]
    fn tab_walks_the_settings_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::app::bind_view_keys(cx);
        });
        let provider: Arc<dyn crate::data::ChatProvider> = crate::fake::FakeProvider::new();
        let keep = Rc::new(std::cell::RefCell::new(None));
        let slot = keep.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                cx.open_window(Default::default(), move |window, cx| {
                    let view =
                        cx.new(|cx| SettingsView::new_at(services, Page::General, window, cx));
                    *slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("the window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let view = keep.borrow().clone().expect("the settings view");
        let root = view.read_with(cx, |v, _| v.focus.clone());
        cx.update(|window, _| assert!(root.is_focused(window), "the root holds the focus"));
        cx.simulate_keystrokes("tab");
        let first = cx.update(|window, cx| window.focused(cx));
        assert!(first.is_some(), "Tab focused something");
        cx.update(|window, _| assert!(!root.is_focused(window), "Tab left the root"));
        cx.simulate_keystrokes("tab");
        let second = cx.update(|window, cx| window.focused(cx));
        assert!(second.is_some() && second != first, "a second Tab moves on");
        cx.simulate_keystrokes("shift-tab");
        let back = cx.update(|window, cx| window.focused(cx));
        assert_eq!(back, first, "⇧Tab goes back");
    }

    #[gpui::test]
    fn lazy_settings_panes_build_only_the_shown_tab_and_walk_all_panes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::app::bind_view_keys(cx);
            super::prefs::stop_saving();
        });
        let provider: Arc<dyn crate::data::ChatProvider> = crate::fake::FakeProvider::new();
        let keep = Rc::new(std::cell::RefCell::new(None));
        let slot = keep.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                cx.open_window(Default::default(), move |window, cx| {
                    let view =
                        cx.new(|cx| SettingsView::new_at(services, Page::General, window, cx));
                    *slot.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("the window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = keep.borrow().clone().expect("the settings view");
        view.read_with(cx, |v, app| {
            assert!(v.general.is_some(), "active pane built");
            assert!(
                v.general().is_some_and(|g| !g.read(app).has_ai_panels()),
                "GeneralPage skips building AI panels unless ai_here is requested"
            );
            assert!(
                v.account.is_none()
                    && v.notifications.is_none()
                    && v.members.is_none()
                    && v.memory.is_none()
                    && v.mine.is_none()
                    && v.machines.is_none()
                    && v.appearance.is_none()
                    && v.shortcuts.is_none(),
                "inactive panes stay unbuilt until visited"
            );
            assert_eq!(
                v.title_of(Page::Mine, app),
                crate::copy::memory::PERSON_TITLE
            );
        });
        // Walking every pane via `select` builds each on render without panicking.
        for page in Page::ALL {
            cx.update(|_, cx| view.update(cx, |v, cx| v.select(page, cx)));
            cx.run_until_parked();
        }
        view.read_with(cx, |v, app| {
            assert!(
                v.general.is_some()
                    && v.account.is_some()
                    && v.notifications.is_some()
                    && v.members.is_some()
                    && v.memory.is_some()
                    && v.mine.is_some()
                    && v.machines.is_some()
                    && v.appearance.is_some()
                    && v.shortcuts.is_some(),
                "every visited pane is now built"
            );
            assert!(
                v.notifications()
                    .is_some_and(|n| n.read(app).preferences().is_some()),
                "`select` refreshes lazy NotificationsPage on first render"
            );
            assert!(
                v.members().is_some_and(|m| m.read(app).rules().is_some()),
                "`select` refreshes lazy MembersPage rules on first render"
            );
        });
    }
}
