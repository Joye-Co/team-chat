//! The root view, the shared services that every view gets, navigation state,
//! the change hub, windows, menus and actions.
//!
//! Data flow:
//! - `Services::provider` is the [`ChatProvider`]: views read snapshots from it
//!   and call its commands. It never blocks.
//! - `Services::hub` is a [`ChangeHub`] entity. The app drains
//!   `provider.subscribe()` on the main thread and emits each batch as a
//!   [`Changes`] event. A view subscribes with
//!   `cx.subscribe(&services.hub, |this, _, changes: &Changes, cx| ...)`,
//!   re-reads what changed, and calls `cx.notify()`.
//! - `Services::nav` is the [`Navigation`] entity (selected place and topic,
//!   panel state). Views observe it with `cx.observe(&services.nav, ...)` and
//!   change it with `services.nav.update(cx, |nav, cx| nav.open_topic(..., cx))`.

use std::sync::Arc;

use futures::StreamExt;
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement, IntoElement, KeyBinding, ParentElement, Render, Styled, Subscription,
    TitlebarOptions, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, div, point,
    prelude::FluentBuilder as _, px, size,
};

use crate::{
    data::{Change, ChatProvider, GroupId, MemberId, SessionState, TopicId},
    theme,
    views::{
        composer::ComposerView,
        connection_banner::ConnectionBanner,
        login::LoginView,
        rail::RailView,
        shell::{pages::Pages, panes::Panes},
        timeline::TimelineView,
    },
};

gpui::actions!(
    desktop,
    [
        Quit,
        OpenSettings,
        ToggleSettings,
        ToggleSidePanel,
        ToggleSidebar,
        NewTopic,
        MentionInComposer,
        // 添加文件 of a thread-start block: the composer's file picker.
        AttachInComposer,
        // 开个话题: the caret into the composer of the 话题 just opened.
        FocusComposer,
        FocusNext,
        FocusPrev,
        // K-10: F6 / ⌥Tab jump between the window's regions.
        FocusNextRegion,
        FocusPrevRegion,
        // v2 shell (1.1.0)
        ToggleSideChat,
        ToggleTopicRail,
        OpenDesk,
        OpenMembers,
        OpenArtifacts
    ]
);

/// A batch of provider changes, emitted by [`ChangeHub`].
#[derive(Clone, Debug)]
pub struct Changes(pub Vec<Change>);

impl Changes {
    pub fn any(&self, f: impl Fn(&Change) -> bool) -> bool {
        self.0.iter().any(f)
    }

    /// True when the batch touches the messages, typing or 产出 of this topic.
    pub fn touches_topic(&self, group_id: &str, topic_id: &str) -> bool {
        self.any(|c| match c {
            Change::Messages {
                group_id: g,
                topic_id: t,
            }
            | Change::Typing {
                group_id: g,
                topic_id: t,
            }
            | Change::Artifacts {
                group_id: g,
                topic_id: t,
            } => g == group_id && t == topic_id,
            _ => false,
        })
    }
}

/// Re-emits provider change batches on the main thread.
pub struct ChangeHub;

impl EventEmitter<Changes> for ChangeHub {}

impl ChangeHub {
    pub fn start(provider: &Arc<dyn ChatProvider>, cx: &mut App) -> Entity<ChangeHub> {
        let hub = cx.new(|_| ChangeHub);
        let mut rx = provider.subscribe();
        let weak = hub.downgrade();
        cx.spawn(async move |cx| {
            while let Some(batch) = rx.next().await {
                if weak.update(cx, |_, cx| cx.emit(Changes(batch))).is_err() {
                    break;
                }
            }
        })
        .detach();
        hub
    }
}

/// Where the user is.
///
/// v2 (1.1.0): the page follows from the place and the open 话题, see
/// [`Navigation::page`]. A 话题 page is "a 话题 is open" with a `Group`
/// place; `Todo` is the v1 待办 list, which v2 shows as the desk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    /// The 待办 list (v1). v2 draws it as the 首页 desk.
    Todo,
    Group(GroupId),
    /// 首页: the desk.
    Desk,
    /// 成员, with one member's detail open.
    Members(Option<MemberId>),
    /// 产出: every 产出.
    Artifacts,
    /// One 产出 (`version: None` is the current one).
    Artifact {
        id: String,
        version: Option<u32>,
    },
}

/// The page the main window shows (v2 shell: rail | page | pane).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Desk,
    Topic,
    Group,
    Members,
    Artifacts,
    Artifact,
}

/// The pane at the right of a page. Panes show only on 话题 pages, except
/// [`RightPane::Artifact`], which any page can open.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum RightPane {
    None,
    /// The topic rail (负责, 计划, 改动, 产出 …): the default.
    #[default]
    TopicRail,
    /// 单独问 with this member (⌘;).
    SideChat(MemberId),
    /// 实时查看 of this run.
    Live(String),
    /// A 产出 beside the 话题.
    Artifact {
        id: String,
        version: Option<u32>,
    },
    /// 改动 (the PR of the 话题).
    Changes,
    /// 群资料 beside a 群聊: 成员, 通知, 群里的决定, 最近的产出, 在哪干活.
    /// The 群聊's 详情, as the inspector is a 话题's.
    GroupInfo,
}

impl RightPane {
    /// Same kind of pane, whatever it shows.
    pub fn same_kind(&self, other: &RightPane) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// How the left rail lists work (设置 → 外观 → 侧栏样式). Kept locally in
/// `layout.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum RailMode {
    /// A: 话题 grouped by 群, each row with its live state (default).
    #[default]
    Work,
    /// B: 需要你 / 在做 / 做完了 · 今天, with 群 as filter chips.
    Attention,
    /// C: members, each expandable to the 话题 it works on.
    Member,
}

impl RailMode {
    pub const ALL: [RailMode; 3] = [RailMode::Work, RailMode::Attention, RailMode::Member];

    /// The name in `layout.json`.
    pub fn slug(self) -> &'static str {
        match self {
            RailMode::Work => "work",
            RailMode::Attention => "attention",
            RailMode::Member => "member",
        }
    }

    pub fn from_slug(slug: &str) -> Option<RailMode> {
        RailMode::ALL.into_iter().find(|m| m.slug() == slug)
    }
}

/// Navigation state shared by the views of one main window.
pub struct Navigation {
    pub place: Option<Place>,
    /// The open topic: (group id, topic id). `None` with a group place means
    /// the composer starts a new topic.
    pub topic: Option<(GroupId, TopicId)>,
    /// Closed by default; opens by hand, or by itself once per topic
    /// (DESIGN.md §8.1). Never shown with no topic open.
    pub side_panel_open: bool,
    /// Topics where the side panel no longer opens by itself: it did once,
    /// or the user closed it there.
    side_panel_settled: std::collections::HashSet<(GroupId, TopicId)>,
    pub developer_view: bool,
    /// The side panel tab: 0 = 详情, 1 = 过程.
    pub side_panel_tab: usize,
    /// A message to scroll to and highlight (from search).
    pub focus: Option<FocusRequest>,
    /// When the side panel last opened by itself: its content fades in
    /// (§12). `None` after a manual open.
    pub side_panel_auto_at: Option<std::time::Instant>,
    /// The pointer is over the topic header: the side panel does not open by
    /// itself then, so the header buttons never move under the pointer.
    pub header_hovered: bool,
    /// ⌘⇧S hid the sidebar (§4.4).
    pub sidebar_hidden: bool,
    /// The main window is in full screen: no traffic lights, so the sidebar
    /// toggle moves to the leading edge (NATIVE.md §2).
    pub fullscreen: bool,
    /// v2: the pane at the right of a 话题 page.
    pub right_pane: RightPane,
    /// v2: how the rail lists work.
    pub rail_mode: RailMode,
    /// Where an 产出 page was opened from (the place and the open 话题), so its back
    /// button returns there. Set when the page opens from somewhere else.
    pub artifact_return: Option<ArtifactReturn>,
    /// Places left behind and ahead (⌘[ / ⌘]).
    history: crate::history::History<Location>,
    /// The next move is a step of a walk with ↑↓ through the sidebar.
    replace_next: bool,
    /// The last move was such a step: the next step replaces the place
    /// instead of keeping it, so ⌘[ goes back to where the walk began.
    walking: bool,
}

pub type ArtifactReturn = (Option<Place>, Option<(GroupId, TopicId)>);

/// One place of the window's history: the place and the open 话题.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub place: Option<Place>,
    pub topic: Option<(GroupId, TopicId)>,
}

impl Location {
    /// A move from `self` to `next` that only changes what one page shows
    /// (another member on 成员, another version of one 产出): it replaces
    /// the place instead of adding one.
    fn same_page(&self, next: &Location) -> bool {
        match (&self.place, &next.place) {
            (Some(Place::Members(_)), Some(Place::Members(_))) => self.topic == next.topic,
            (Some(Place::Artifact { id: a, .. }), Some(Place::Artifact { id: b, .. })) => {
                a == b && self.topic == next.topic
            }
            _ => false,
        }
    }
}

/// Scroll the open topic to this message and highlight it. `serial` grows
/// with every request, so the same message can be asked for again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusRequest {
    pub group_id: GroupId,
    pub topic_id: TopicId,
    pub message_id: String,
    /// The message's `created_seq` (0 when unknown).
    pub seq: u64,
    pub serial: u64,
    /// The search that found it, when it was opened from search results:
    /// the 话题 shows the search bar (query, `2 / 7`, previous and next).
    pub search: Option<SearchContext>,
}

/// The hits of one search in one 话题, newest first, and the one shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchContext {
    pub query: String,
    /// `(message id, created_seq)` of every hit in this 话题.
    pub hits: Vec<(String, u64)>,
    pub index: usize,
}

impl Navigation {
    /// Forgets the place of another account (the window shows a different
    /// account now); the window's own choices (sidebar, rail mode) stay.
    pub fn reset_place(&mut self, cx: &mut Context<Self>) {
        self.place = None;
        self.topic = None;
        self.focus = None;
        self.side_panel_open = false;
        self.side_panel_settled.clear();
        self.side_panel_auto_at = None;
        self.right_pane = RightPane::default();
        self.artifact_return = None;
        self.history.clear();
        self.replace_next = false;
        self.walking = false;
        cx.notify();
    }

    pub fn new() -> Self {
        Self {
            place: None,
            topic: None,
            side_panel_open: false,
            side_panel_settled: Default::default(),
            developer_view: false,
            side_panel_tab: 0,
            focus: None,
            side_panel_auto_at: None,
            header_hovered: false,
            sidebar_hidden: false,
            fullscreen: false,
            right_pane: RightPane::default(),
            rail_mode: RailMode::default(),
            artifact_return: None,
            history: Default::default(),
            replace_next: false,
            walking: false,
        }
    }

    /// Where the window is.
    pub fn here(&self) -> Location {
        Location {
            place: self.place.clone(),
            topic: self.topic.clone(),
        }
    }

    /// Moves to `place` with `topic` open, keeping the place it leaves to go
    /// back to. `false` when it is there already.
    fn go(&mut self, place: Option<Place>, topic: Option<(GroupId, TopicId)>) -> bool {
        let next = Location { place, topic };
        let here = self.here();
        let step = std::mem::take(&mut self.replace_next);
        if here == next {
            return false;
        }
        let blank = here.place.is_none() && here.topic.is_none();
        let replace = step && self.walking;
        self.walking = step;
        if !replace && !blank && !here.same_page(&next) {
            self.history.push(here);
        }
        self.place = next.place;
        self.topic = next.topic;
        true
    }

    /// The next move is a step of a walk with ↑↓ through the sidebar.
    pub fn replace_next(&mut self) {
        self.replace_next = true;
    }

    /// Where ⌘[ leads now.
    pub fn previous(&self) -> Option<&Location> {
        self.history.peek_back(&self.here())
    }

    /// ⌘[: back to the place before. Its 话题 opens where it was left
    /// (`timeline/resume.rs`).
    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(to) = self.history.back(self.here()) {
            self.arrive(to, cx);
        }
    }

    /// ⌘]: forward again after going back.
    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(to) = self.history.forward(self.here()) {
            self.arrive(to, cx);
        }
    }

    fn arrive(&mut self, to: Location, cx: &mut Context<Self>) {
        self.replace_next = false;
        self.walking = false;
        self.place = to.place;
        self.topic = to.topic;
        cx.notify();
    }

    /// Forgets the kept places that no longer exist (a 群 left, a 话题
    /// deleted): `exists` says whether a 群 and 话题 are still there.
    pub fn forget_gone(&mut self, exists: impl Fn(&GroupId, Option<&TopicId>) -> bool) {
        self.history.retain(|l| {
            let group_ok = match &l.place {
                Some(Place::Group(g)) => exists(g, None),
                _ => true,
            };
            group_ok && l.topic.as_ref().is_none_or(|(g, t)| exists(g, Some(t)))
        });
    }

    /// The page to show (v2 shell).
    pub fn page(&self) -> Page {
        match (&self.place, &self.topic) {
            (Some(Place::Members(_)), _) => Page::Members,
            (Some(Place::Artifacts), _) => Page::Artifacts,
            (Some(Place::Artifact { .. }), _) => Page::Artifact,
            (_, Some(_)) => Page::Topic,
            (Some(Place::Group(_)), None) => Page::Group,
            (Some(Place::Desk | Place::Todo) | None, None) => Page::Desk,
        }
    }

    /// 首页.
    pub fn open_desk(&mut self, cx: &mut Context<Self>) {
        self.go(Some(Place::Desk), None);
        cx.notify();
    }

    /// 成员, with `member` selected.
    pub fn open_members(&mut self, member: Option<MemberId>, cx: &mut Context<Self>) {
        self.go(Some(Place::Members(member)), None);
        cx.notify();
    }

    /// 产出: the list.
    pub fn open_artifacts(&mut self, cx: &mut Context<Self>) {
        self.go(Some(Place::Artifacts), None);
        cx.notify();
    }

    /// One 产出 page. The place it opens from is kept for its back button; another version
    /// of a 产出 already open keeps the place it came from.
    pub fn open_artifact(&mut self, id: String, version: Option<u32>, cx: &mut Context<Self>) {
        if !matches!(self.place, Some(Place::Artifact { .. })) {
            self.artifact_return = Some((self.place.clone(), self.topic.clone()));
        }
        // The page shows the 产出 itself: the same one in the right pane would be twice.
        if matches!(&self.right_pane, RightPane::Artifact { id: open, .. } if *open == id) {
            self.right_pane = RightPane::None;
        }
        self.go(Some(Place::Artifact { id, version }), None);
        cx.notify();
    }

    /// The 产出 page's back button: back to the 话题 (or page) it was opened from, else
    /// the 产出 list.
    pub fn back_from_artifact(&mut self, cx: &mut Context<Self>) {
        match self.artifact_return.take() {
            Some((place, topic)) if place.is_some() || topic.is_some() => {
                self.go(place, topic);
                cx.notify();
            }
            _ => self.open_artifacts(cx),
        }
    }

    /// Opens a 产出 from a message or card: in the right pane next to the open 话题, so
    /// the conversation stays; the full page only when no 话题 is open.
    pub fn show_artifact(&mut self, id: String, version: Option<u32>, cx: &mut Context<Self>) {
        if self.page() == Page::Topic {
            self.set_right_pane(RightPane::Artifact { id, version }, cx);
        } else {
            self.open_artifact(id, version, cx);
        }
    }

    /// The pane that shows now: the chosen one on a 话题 page, an 产出 pane
    /// anywhere, else none.
    pub fn visible_pane(&self) -> RightPane {
        match (&self.right_pane, self.page()) {
            // The 群聊 has no inspector (负责, 计划 … are a 话题's); its
            // 详情 is 群资料, which a 话题 shows as its own 详情.
            (RightPane::TopicRail, Page::Topic) if self.chat_open().is_some() => RightPane::None,
            (RightPane::GroupInfo, Page::Topic) if self.chat_open().is_none() => {
                RightPane::TopicRail
            }
            (pane, Page::Topic) => pane.clone(),
            (RightPane::Artifact { .. }, _) => self.right_pane.clone(),
            _ => RightPane::None,
        }
    }

    /// Sets the pane by hand. Closing it remembers the 话题, so nothing opens
    /// there by itself again.
    pub fn set_right_pane(&mut self, pane: RightPane, cx: &mut Context<Self>) {
        if pane == RightPane::None
            && let Some(topic) = self.topic.clone()
        {
            self.side_panel_settled.insert(topic);
        }
        self.side_panel_auto_at = None;
        if self.right_pane != pane {
            self.right_pane = pane;
            cx.notify();
        }
    }

    /// A title bar button: opens `pane`, or closes it when that kind of pane
    /// shows already (the rail toggle, 单独问 ⌘;, 产出, 电脑, 改动).
    pub fn toggle_pane(&mut self, pane: RightPane, cx: &mut Context<Self>) {
        let next = if self.visible_pane().same_kind(&pane) {
            RightPane::None
        } else {
            pane
        };
        self.set_right_pane(next, cx);
    }

    /// 详情 (⌘⌥I): 群资料 beside a 群聊, the inspector beside a 话题.
    pub fn toggle_details(&mut self, cx: &mut Context<Self>) {
        let pane = if self.chat_open().is_some() {
            RightPane::GroupInfo
        } else {
            RightPane::TopicRail
        };
        self.toggle_pane(pane, cx);
    }

    /// ⌘;: 单独问 with `member` (the default member when `None`).
    pub fn toggle_side_chat(&mut self, member: Option<MemberId>, cx: &mut Context<Self>) {
        match member {
            Some(m) => self.toggle_pane(RightPane::SideChat(m), cx),
            None if matches!(self.visible_pane(), RightPane::SideChat(_)) => {
                self.set_right_pane(RightPane::None, cx)
            }
            None => {}
        }
    }

    /// Opens `pane` by itself (a run started, the first 产出 came), once per
    /// 话题 and never after the user closed the pane there (§8.1 rule).
    #[allow(dead_code)]
    pub fn auto_open_pane(&mut self, pane: RightPane, cx: &mut Context<Self>) {
        let Some(topic) = self.topic.clone() else {
            return;
        };
        // The 群聊 is a conversation: a member's run there opens nothing.
        if crate::data::is_main_topic(&topic.1) {
            return;
        }
        if self.header_hovered || self.side_panel_settled.contains(&topic) {
            return;
        }
        self.side_panel_settled.insert(topic);
        if self.right_pane != pane {
            self.right_pane = pane;
            self.side_panel_auto_at = Some(std::time::Instant::now());
            cx.notify();
        }
    }

    /// Changes how the rail lists work (saved by the caller, see
    /// `views::shell::layout`).
    pub fn set_rail_mode(&mut self, mode: RailMode, cx: &mut Context<Self>) {
        if self.rail_mode != mode {
            self.rail_mode = mode;
            cx.notify();
        }
    }

    pub fn open_todo(&mut self, cx: &mut Context<Self>) {
        self.go(Some(Place::Todo), self.topic.clone());
        cx.notify();
    }

    pub fn open_group(&mut self, group_id: GroupId, cx: &mut Context<Self>) {
        if self.place.as_ref() != Some(&Place::Group(group_id.clone())) {
            self.go(Some(Place::Group(group_id)), None);
            cx.notify();
        }
    }

    /// Opens the 群's own chat, the 群聊 (1.1.1): what a click on a 群 or a
    /// 私聊 in the sidebar opens. The 群 page with its 话题 lists is
    /// [`Navigation::open_group`].
    pub fn open_group_chat(&mut self, group_id: GroupId, cx: &mut Context<Self>) {
        let topic = crate::data::main_topic_id(&group_id);
        self.open_topic(group_id, topic, cx);
    }

    /// The 群 page (its 话题 lists) also from its 群聊 or one of its 话题,
    /// which [`Navigation::open_group`] leaves open.
    pub fn open_group_page(&mut self, group_id: GroupId, cx: &mut Context<Self>) {
        self.go(Some(Place::Group(group_id)), None);
        cx.notify();
    }

    /// The 群 whose 群聊 is open.
    pub fn chat_open(&self) -> Option<&GroupId> {
        self.topic
            .as_ref()
            .filter(|(g, t)| *t == crate::data::main_topic_id(g))
            .map(|(g, _)| g)
    }

    pub fn open_topic(&mut self, group_id: GroupId, topic_id: TopicId, cx: &mut Context<Self>) {
        let place = if self.place == Some(Place::Todo) {
            self.place.clone()
        } else {
            Some(Place::Group(group_id.clone()))
        };
        self.go(place, Some((group_id, topic_id)));
        cx.notify();
    }

    /// Opens a topic in its group and asks the timeline to show one message.
    pub fn open_message(
        &mut self,
        group_id: GroupId,
        topic_id: TopicId,
        message_id: String,
        seq: u64,
        cx: &mut Context<Self>,
    ) {
        self.open_message_found(group_id, topic_id, message_id, seq, None, cx)
    }

    /// Opens a topic at a search hit: like [`Self::open_message`], with the
    /// search that found it, so the 话题 shows its search bar.
    pub fn open_search_hit(
        &mut self,
        group_id: GroupId,
        topic_id: TopicId,
        search: SearchContext,
        cx: &mut Context<Self>,
    ) {
        let Some((message_id, seq)) = search.hits.get(search.index).cloned() else {
            return;
        };
        self.open_message_found(group_id, topic_id, message_id, seq, Some(search), cx)
    }

    fn open_message_found(
        &mut self,
        group_id: GroupId,
        topic_id: TopicId,
        message_id: String,
        seq: u64,
        search: Option<SearchContext>,
        cx: &mut Context<Self>,
    ) {
        let serial = self.focus.as_ref().map_or(0, |f| f.serial) + 1;
        self.go(
            Some(Place::Group(group_id.clone())),
            Some((group_id.clone(), topic_id.clone())),
        );
        self.focus = Some(FocusRequest {
            group_id,
            topic_id,
            message_id,
            seq,
            serial,
            search,
        });
        cx.notify();
    }

    /// Clears the open topic so the composer starts a new one in the current group.
    pub fn new_topic(&mut self, cx: &mut Context<Self>) {
        self.go(self.place.clone(), None);
        cx.notify();
    }

    /// The group the composer writes into.
    pub fn current_group(&self) -> Option<GroupId> {
        match (&self.topic, &self.place) {
            (Some((g, _)), _) => Some(g.clone()),
            (None, Some(Place::Group(g))) => Some(g.clone()),
            _ => None,
        }
    }

    pub fn toggle_side_panel(&mut self, cx: &mut Context<Self>) {
        self.set_side_panel_open(!self.side_panel_open, cx);
    }

    /// Opens or closes the side panel by hand. A close is remembered for the
    /// open topic: the panel does not open by itself there again.
    pub fn set_side_panel_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if !open && let Some(topic) = self.topic.clone() {
            self.side_panel_settled.insert(topic);
        }
        self.side_panel_auto_at = None;
        if self.side_panel_open != open {
            self.side_panel_open = open;
            cx.notify();
        }
    }

    /// Opens the side panel by itself (a bot started work or the first 产出
    /// arrived), once per topic and never after the user closed it there.
    pub fn auto_open_side_panel(&mut self, cx: &mut Context<Self>) {
        let Some(topic) = self.topic.clone() else {
            return;
        };
        // Wait while the pointer is on the topic header: opening would move
        // its buttons under the pointer. The next change tries again.
        if self.header_hovered || self.side_panel_settled.contains(&topic) {
            return;
        }
        self.side_panel_settled.insert(topic);
        if !self.side_panel_open {
            self.side_panel_open = true;
            self.side_panel_auto_at = Some(std::time::Instant::now());
            cx.notify();
        }
    }

    /// The pointer entered or left the topic header.
    pub fn set_header_hovered(&mut self, hovered: bool) {
        self.header_hovered = hovered;
    }

    /// ⌘⇧S: hides or shows the sidebar.
    /// Where the sidebar toggle sits: right after the traffic lights, or at
    /// the leading edge in full screen. It stays there whether the sidebar is
    /// shown or hidden.
    pub fn sidebar_toggle_x(&self) -> gpui::Pixels {
        // No lights in full screen, and none off the Mac (the window buttons
        // are in the caption strip above).
        if self.fullscreen || crate::ui::native::window_chrome::drawn() {
            theme::SIDEBAR_TOGGLE_X_FULLSCREEN
        } else {
            theme::SIDEBAR_TOGGLE_X
        }
    }

    /// Where a page's title starts with the sidebar hidden: past the toggle.
    pub fn sidebar_hidden_inset(&self) -> gpui::Pixels {
        self.sidebar_toggle_x() + theme::SIDEBAR_TOGGLE_ROOM
    }

    pub fn set_fullscreen(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.fullscreen != on {
            self.fullscreen = on;
            cx.notify();
        }
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_hidden = !self.sidebar_hidden;
        cx.notify();
    }

    pub fn set_side_panel_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        if self.side_panel_tab != tab {
            self.side_panel_tab = tab;
            cx.notify();
        }
    }

    pub fn set_developer_view(&mut self, on: bool, cx: &mut Context<Self>) {
        self.developer_view = on;
        cx.notify();
    }
}

impl Default for Navigation {
    fn default() -> Self {
        Self::new()
    }
}

/// What every view gets.
#[derive(Clone)]
pub struct Services {
    pub provider: Arc<dyn ChatProvider>,
    pub hub: Entity<ChangeHub>,
    pub nav: Entity<Navigation>,
    /// Keeps the live statuses of member characters (`characters::StatusBoard`).
    #[allow(dead_code)]
    pub characters: Entity<crate::characters::StatusTracker>,
}

impl Services {
    pub fn new(provider: Arc<dyn ChatProvider>, cx: &mut App) -> Self {
        let hub = ChangeHub::start(&provider, cx);
        let nav = cx.new(|_| Navigation::new());
        let characters = crate::characters::StatusTracker::start(&provider, &hub, cx);
        let services = Self {
            provider,
            hub,
            nav,
            characters,
        };
        // --- inc-host track: the 产出 page host (data, asks, new versions) ---
        crate::views::artifacts::host::start(&services, cx);
        // --- end inc-host track ---
        // inc-refs: 引用提问 reaches the provider and the navigation from element callbacks.
        crate::views::refs::install(&services, cx);
        services
    }

    /// My member id, when signed in.
    pub fn me(&self) -> Option<String> {
        match self.provider.session() {
            SessionState::SignedIn { me, .. } => Some(me.id),
            _ => None,
        }
    }
}

/// Called once per frame after the first frame; see `main.rs` self-tests.
pub type FirstFrameHook = Box<dyn FnOnce(&mut Window, &mut App)>;

/// The main window's [`RootView`] when `window` is the main window. `gpui_kit::open_window`
/// wraps every window's view in `base::Root`, so `window.root::<RootView>()` is always
/// `None`: look inside the wrapper.
pub fn root_view(window: &Window, cx: &App) -> Option<Entity<RootView>> {
    let root = window.root::<gpui_base::Root>().flatten()?;
    root.read(cx).view().clone().downcast::<RootView>().ok()
}

/// The root view of the main window: login, or the v2 shell (1.1.0): the
/// left rail | the page (title bar + body) | the right pane. See
/// `views/shell` for the pages and panes and who owns each.
///
/// The v1 sidebar, topic list and side panel (`views/sidebar.rs`,
/// `topic_list.rs`, `side_panel.rs`) still build but are not drawn; the
/// final 1.1.0 integration deletes them.
pub struct RootView {
    services: Services,
    rail: Entity<RailView>,
    timeline: Entity<TimelineView>,
    composer: Entity<ComposerView>,
    pages: Pages,
    panes: Panes,
    login: Entity<LoginView>,
    #[allow(dead_code)]
    banner: Entity<ConnectionBanner>,
    #[allow(dead_code)]
    update_banner: Entity<crate::updater::banner::UpdateBanner>,
    first_frame: Option<FirstFrameHook>,
    /// v12/shell: draw as an inactive window (a self-test scene).
    show_inactive: bool,
    /// The sidebar's width: dragged on its trailing edge, kept on this Mac
    /// by the app (self-tests draw the default).
    columns: crate::views::columns::Columns,
    /// The sidebar and the right pane slide open and shut (their width).
    left_reveal: Reveal,
    right_reveal: Reveal,
    /// The pane drawn while the right pane slides shut.
    last_pane: RightPane,
    /// The app's own focus, on its root: a fresh window focuses it, so the
    /// first Tab goes through the app's `FocusNext` handler (it is not a
    /// tab stop, so that Tab lands on the first control).
    focus: FocusHandle,
    /// The account the window shows (server, member id): another account
    /// signed in opens a fresh window for it.
    account: Option<(String, String)>,
    /// The image viewer over the whole window, while it is open.
    lightbox: Option<(
        Entity<crate::views::files::lightbox::Lightbox>,
        Subscription,
    )>,
    /// Signed in, and has a 群: read from the provider once per change, so
    /// a frame (an animation redraws the whole window) reads no store.
    shell_facts: Option<(bool, bool)>,
    _subscriptions: Vec<Subscription>,
}

/// The signed-in account: (server, member id).
fn shown_account(services: &Services) -> Option<(String, String)> {
    match services.provider.session() {
        SessionState::SignedIn { me, server_url } => Some((server_url, me.id)),
        _ => None,
    }
}

impl RootView {
    pub fn new(
        services: Services,
        first_frame: Option<FirstFrameHook>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::views::nav::attach_window(window, cx);
        // Focus the app root before the views below build: a view that takes
        // the focus itself (the login field) still wins.
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut subscriptions = vec![
            theme::follow_system(window, cx),
            cx.subscribe_in(
                &services.hub,
                window,
                |this, _, changes: &Changes, window, cx| {
                    this.shell_facts = None;
                    if changes.any(|c| matches!(c, Change::Session))
                        && this.account_changed(window, cx)
                    {
                        return;
                    }
                    // Groups too: the first 群 replaces the welcome (§8.5).
                    // v12/fx-shell: Connection too: the toolbar subtitle says
                    // 连接已断开 · n 秒后重连 while it is down.
                    if changes
                        .any(|c| matches!(c, Change::Session | Change::Groups | Change::Connection))
                    {
                        cx.notify();
                    }
                },
            ),
            cx.observe(&services.nav, |_, _, cx| cx.notify()),
        ];
        // Alt+Tab is not a tap of Alt (the menus' key, WINDOWS.md §2), and neither is the
        // Alt that GPUI presses to bring this window to the front.
        #[cfg(not(target_os = "macos"))]
        subscriptions.push(cx.observe_window_activation(window, |_, _, cx| {
            crate::views::nav::menus::window_activation_changed(cx)
        }));
        // App-level banners (connection, update).
        let banner = cx.new(|cx| ConnectionBanner::new(services.clone(), cx));
        let update_banner = cx.new(crate::updater::banner::UpdateBanner::new);
        crate::views::banners::register(update_banner.clone(), banner.clone(), cx);
        let timeline = cx.new(|cx| TimelineView::new(services.clone(), cx));
        let composer = cx.new(|cx| ComposerView::new(services.clone(), window, cx));
        // The v2 shell draws its own header bar and uses the v2 timeline/composer style.
        timeline.update(cx, |t, cx| {
            t.set_show_header(false, cx);
            t.set_v2(true, cx);
        });
        composer.update(cx, |c, cx| c.set_v2(true, cx));
        // 回复, a click on an avatar and 重新编辑 land in the composer.
        let composer_for_timeline = composer.clone();
        subscriptions.push(cx.subscribe_in(
            &timeline,
            window,
            move |_, _, event: &crate::views::timeline::TimelineEvent, window, cx| {
                use crate::views::timeline::TimelineEvent;
                composer_for_timeline.update(cx, |composer, cx| match event {
                    TimelineEvent::Quote {
                        group_id,
                        topic_id,
                        message_id,
                        author_id,
                    } => composer.quote_message(
                        group_id,
                        topic_id,
                        message_id.clone(),
                        author_id.as_deref(),
                        window,
                        cx,
                    ),
                    TimelineEvent::Mention { member_id } => {
                        composer.mention_member(member_id, window, cx)
                    }
                    TimelineEvent::Reedit {
                        group_id,
                        topic_id,
                        body,
                        mentions,
                    } => composer.restore_recalled(group_id, topic_id, body, mentions, window, cx),
                });
            },
        ));
        let pages = Pages::new(&services, timeline.clone(), composer.clone());
        let panes = Panes::new(&services);
        let rail = cx.new(|cx| RailView::new(services.clone(), window, cx));
        let services_for_account = services.clone();
        // --- v12/behavior ---
        subscriptions.extend(crate::views::nav::menus::watch_menu_state(
            &services, &rail, cx,
        ));
        // --- end v12/behavior ---
        Self {
            rail,
            timeline,
            composer,
            pages,
            panes,
            login: cx.new(|cx| LoginView::new(services.clone(), window, cx)),
            banner,
            update_banner,
            services,
            first_frame,
            show_inactive: false,
            columns: crate::views::columns::Columns::default(),
            left_reveal: Reveal::default(),
            right_reveal: Reveal::default(),
            last_pane: RightPane::None,
            focus,
            account: shown_account(&services_for_account),
            lightbox: None,
            shell_facts: None,
            _subscriptions: subscriptions,
        }
    }

    /// Another account is shown now (switched in the account menu, or the
    /// signed-out one gave its place to the next): the window opens again
    /// on that account's saved place, so no view keeps the other account's
    /// 群, 话题 or drafts. Returns true when it does.
    fn account_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let now = shown_account(&self.services);
        let changed = matches!((&self.account, &now), (Some(old), Some(new)) if old != new);
        if now.is_some() {
            self.account = now;
        }
        if !changed {
            return false;
        }
        let services = self.services.clone();
        window.defer(cx, move |window, cx| {
            services.nav.update(cx, |nav, cx| nav.reset_place(cx));
            crate::views::nav::restore(&services, cx);
            match open_main_window(services, true, None, cx) {
                Ok(_) => window.remove_window(),
                Err(e) => eprintln!("failed to open the window: {e}"),
            }
        });
        true
    }

    pub fn services(&self) -> &Services {
        &self.services
    }

    #[allow(dead_code)]
    pub fn login(&self) -> &Entity<LoginView> {
        &self.login
    }

    // --- v12/behavior ---
    /// The left rail (the screenshot scenes right-click its rows).
    pub fn rail(&self) -> &Entity<RailView> {
        &self.rail
    }
    // --- end v12/behavior ---

    pub fn timeline(&self) -> &Entity<TimelineView> {
        &self.timeline
    }

    pub fn composer(&self) -> &Entity<ComposerView> {
        &self.composer
    }

    #[allow(dead_code)]
    pub fn pages(&self) -> &Pages {
        &self.pages
    }

    #[allow(dead_code)]
    pub fn panes(&self) -> &Panes {
        &self.panes
    }
}

/// A side column that slides open and shut: its width goes 0 → 1 of its
/// own over `motion::COLUMN_OPEN` (shut: `COLUMN_CLOSE`) on the drawer
/// curve; at once under
/// Reduce Motion and on the first frame. A toggle in the middle starts from
/// where the column is.
#[derive(Default)]
struct Reveal {
    shown: Option<bool>,
    from: f32,
    at: Option<std::time::Instant>,
}

impl Reveal {
    /// How open the column is (0 shut, 1 open) and whether it still moves.
    fn frac(&mut self, shown: bool, reduce: bool) -> (f32, bool) {
        let target = if shown { 1. } else { 0. };
        match self.shown {
            None => self.shown = Some(shown),
            Some(was) if was != shown => {
                let (now, _) = self.current(1. - target);
                self.shown = Some(shown);
                self.from = now;
                self.at = (!reduce).then(std::time::Instant::now);
            }
            _ => {}
        }
        self.current(target)
    }

    fn current(&mut self, target: f32) -> (f32, bool) {
        let Some(at) = self.at else {
            return (target, false);
        };
        let span = if target > 0.5 {
            theme::motion::COLUMN_OPEN
        } else {
            theme::motion::COLUMN_CLOSE
        };
        let t = at.elapsed().as_secs_f32() / span.as_secs_f32();
        if t >= 1. {
            self.at = None;
            return (target, false);
        }
        let e = theme::motion::drawer().sample(t);
        (self.from + (target - self.from) * e, true)
    }
}

impl RootView {
    /// The sidebar's resize handle: an 8 pt strip on its trailing edge with
    /// the resize cursor. A drag resizes 1:1 (200–320 pt, rubber band past
    /// the bounds); a double-click resets the width.
    /// The sidebar toggle (隐藏侧栏 / 显示侧栏, ⌃⌘S): one button at one place
    /// over the window, right after the traffic lights (the leading edge in
    /// full screen) on the toolbar row's center line, so it never moves when
    /// the sidebar slides open or shut.
    fn sidebar_toggle(&self, active: bool, cx: &App) -> AnyElement {
        use crate::ui::native::metrics;
        let nav = self.services.nav.clone();
        let (x, open) = {
            let n = nav.read(cx);
            (n.sidebar_toggle_x(), !n.sidebar_hidden)
        };
        let name = if open {
            crate::copy::nav::SIDEBAR_HIDE
        } else {
            crate::copy::nav::SIDEBAR_SHOW
        };
        div()
            .absolute()
            .left(x)
            .top((metrics::TOOLBAR_ROW - metrics::TOOLBAR_ITEM) / 2.)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                crate::ui::native::toolbar_item_sym(
                    "sidebar-toggle",
                    crate::ui::Sym::SidebarToggle,
                    name,
                    false,
                    active,
                    cx,
                )
                .on_click(move |_, _, cx| nav.update(cx, |nav, cx| nav.toggle_sidebar(cx))),
            )
            .into_any_element()
    }

    fn sidebar_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::views::columns::Column;
        div()
            .id("sidebar-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(8.))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if e.click_count >= 2 {
                        this.columns.reset(Column::Sidebar);
                    } else {
                        this.columns.start_drag(Column::Sidebar, e.position.x);
                    }
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// The right pane's resize handle: an 8 pt strip centred on its leading edge with the
    /// resize cursor. A drag to the left widens the pane (320–960 pt, rubber band past the
    /// bounds); a double-click resets the width. Every pane kind shares the one width.
    fn right_pane_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::views::columns::Column;
        div()
            .id("right-pane-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .left(px(-4.))
            .w(px(8.))
            .cursor(gpui::CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if e.click_count >= 2 {
                        this.columns.reset(Column::RightPane);
                    } else {
                        this.columns.start_drag(Column::RightPane, e.position.x);
                    }
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// K-10, E3: F6 / ⌥Tab move the focus to the next region of the window
    /// (⇧ to the previous one): the sidebar, then on a 话题 page the thread
    /// and its composer, so a list is a keystroke away, not 26 Tabs.
    fn jump_region(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut regions = Vec::new();
        if !self.services.nav.read(cx).sidebar_hidden {
            regions.push(self.rail.read(cx).focus_handle());
        }
        if self.services.nav.read(cx).page() == Page::Topic {
            regions.push(self.timeline.read(cx).focus_handle());
            regions.push(self.composer.read(cx).input_focus(cx));
        }
        if regions.is_empty() {
            return;
        }
        let current = regions.iter().position(|h| h.contains_focused(window, cx));
        let n = regions.len() as isize;
        let next = match current {
            Some(i) => (i as isize + step).rem_euclid(n) as usize,
            None if step < 0 => regions.len() - 1,
            None => 0,
        };
        window.focus(&regions[next], cx);
        cx.notify();
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.window_body(window, cx).into_any_element();
        use crate::ui::native::window_chrome;
        let framed = if self.show_inactive {
            window_chrome::framed_main_inactive(env!("PRODUCT_NAME"), body, window, cx)
        } else {
            window_chrome::framed_main(env!("PRODUCT_NAME"), body, window, cx)
        };
        // A tap of Alt opens the menus of the title bar (WINDOWS.md §2).
        #[cfg(not(target_os = "macos"))]
        let framed = crate::views::nav::menus::with_menu_bar_key(framed);
        framed
    }
}

impl RootView {
    /// The window's content, under the caption strip off the Mac.
    fn window_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(hook) = self.first_frame.take() {
            window.on_next_frame(hook);
        }
        // A 产出 page this frame does not paint hides after it, even when no page paints.
        crate::ui::web_embed::begin_window_frame(window, cx);
        // T-04: the toasts rest on the composers this window painted last.
        crate::views::composer::floor_frame(cx);
        let k = theme::colors(cx);
        let root = div()
            .id("root")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(k.bg)
            .text_color(k.ink);
        // v12/behavior: the 显示 commands of the rail and the toolbar panes.
        let root =
            crate::views::nav::menus::on_view_commands(root, &self.services, &self.rail)
                .on_action(cx.listener(|this, _: &ToggleSidePanel, _, cx| {
                    // v2: ⌘⌥I toggles 详情 (群资料 beside a 群聊).
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.toggle_details(cx));
                }))
                .on_action(cx.listener(|this, _: &ToggleTopicRail, _, cx| {
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.toggle_details(cx));
                }))
                .on_action(cx.listener(|this, _: &ToggleSideChat, _, cx| {
                    let member = this.services.provider.side_chat_default_member();
                    // inc-refs: ⌘; takes the 话题 composer's chips into 单独问.
                    crate::views::refs::carry_to_side_chat(&this.services, member.as_deref(), cx);
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.toggle_side_chat(member, cx));
                }))
                .on_action(cx.listener(|this, _: &OpenDesk, _, cx| {
                    this.services.nav.update(cx, |nav, cx| nav.open_desk(cx));
                }))
                .on_action(cx.listener(|this, _: &OpenMembers, _, cx| {
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.open_members(None, cx));
                }))
                .on_action(cx.listener(|this, _: &OpenArtifacts, _, cx| {
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.open_artifacts(cx));
                }))
                .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
                .on_action(cx.listener(|this, _: &FocusNextRegion, window, cx| {
                    this.jump_region(1, window, cx)
                }))
                .on_action(cx.listener(|this, _: &FocusPrevRegion, window, cx| {
                    this.jump_region(-1, window, cx)
                }))
                .on_action(|_: &FocusPrev, window, cx| window.focus_prev(cx))
                .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.toggle_sidebar(cx));
                }))
                .on_action(cx.listener(|this, _: &NewTopic, window, cx| {
                    if crate::views::rail::model::cannot_create(&this.services) {
                        return;
                    }
                    // A 话题 lives in a 群. With none to pick (a new team, or
                    // only 私聊) the 新话题 sheet could never start one: the
                    // 新建群 sheet opens instead.
                    if crate::views::rail::model::groups(this.services.provider.as_ref()).is_empty()
                    {
                        use gpui_component::WindowExt as _;
                        if !window.has_active_dialog(cx) {
                            crate::views::nav::dialogs::open_new_group(
                                this.services.clone(),
                                window,
                                cx,
                            );
                        }
                        return;
                    }
                    // v12/overlays: ⌘N opens the 新话题 sheet (NATIVE.md §7.1).
                    let group = this.services.nav.read(cx).current_group();
                    crate::views::nav::new_topic::open_new_topic(
                        this.services.clone(),
                        group,
                        window,
                        cx,
                    );
                }))
                .on_action(cx.listener(|this, _: &MentionInComposer, window, cx| {
                    this.composer
                        .update(cx, |composer, cx| composer.insert_text("@", window, cx));
                }))
                .on_action(cx.listener(|this, _: &AttachInComposer, _, cx| {
                    this.composer
                        .update(cx, |composer, cx| composer.pick_files(cx));
                }))
                .on_action(cx.listener(|this, _: &FocusComposer, window, cx| {
                    this.composer
                        .update(cx, |composer, cx| composer.focus_end(window, cx));
                }));
        let (signed_in, has_groups) = *self.shell_facts.get_or_insert_with(|| {
            let p = &self.services.provider;
            (
                matches!(p.session(), SessionState::SignedIn { .. }),
                !p.groups().is_empty(),
            )
        });
        if !signed_in {
            return root.child(self.login.clone());
        }
        // Signed in, nothing drawn has the focus: none at all, or the login
        // field that took it when the window was made (it is not drawn now).
        // The app root takes it, so the first Tab reaches the first control.
        if window.focused(cx).is_none() || self.login.read(cx).has_focus(window, cx) {
            window.focus(&self.focus, cx);
        }
        // v12/shell: the main window of NATIVE.md §2: the sidebar column
        // flush with the window edge (traffic lights inside it), the page
        // column with its toolbar row, and the inspector edge to edge.
        use crate::views::columns::Column;
        // Off the Mac the sidebar keeps the windowed layout too (the tools at
        // the end of the top row, the search field with the whole width under
        // it): only the traffic lights are missing, so the toggle takes their
        // place at the leading edge (`sidebar_toggle_x`).
        let fullscreen = window.is_fullscreen();
        self.services
            .nav
            .update(cx, |nav, cx| nav.set_fullscreen(fullscreen, cx));
        let hidden_inset = self.services.nav.read(cx).sidebar_hidden_inset();
        let sidebar_w = self.columns.width(Column::Sidebar);
        if self.columns.settling() {
            window.request_animation_frame();
        }
        let handle = self.sidebar_handle(cx);
        let reduce = cx.reduce_motion();
        let sidebar_open = !self.services.nav.read(cx).sidebar_hidden;
        let (left, left_moving) = self.left_reveal.frac(sidebar_open, reduce);
        let pane_now = self.services.nav.read(cx).visible_pane();
        if pane_now != RightPane::None {
            self.last_pane = pane_now.clone();
        }
        let (right, right_moving) = self.right_reveal.frac(pane_now != RightPane::None, reduce);
        if left_moving || right_moving {
            window.request_animation_frame();
        }
        let nav = self.services.nav.read(cx);
        // Drawn while it is open or still sliding shut.
        let rail_shown = left > 0.;
        let active = !self.show_inactive && crate::ui::native::tokens::emphasized(window);
        let root = root.bg(crate::views::shell::chrome::colors(cx).content);
        let rail = rail_shown.then(|| {
            // The column clips the sidebar at its full width, so the sidebar
            // slides under the window edge instead of squeezing its rows.
            div()
                .flex_none()
                .h_full()
                .w(crate::views::shell::chrome::sidebar_room(sidebar_w) * left)
                .overflow_hidden()
                .flex()
                .child(
                    crate::ui::native::sidebar_panel(sidebar_w, cx)
                        .relative()
                        .child(crate::views::shell::chrome::menu_accent(self.rail.clone()))
                        .child(handle),
                )
                .into_any_element()
        });
        // No 群 yet: the sidebar and the 首页 empty state (v12/fx-shell:
        // centered text and two push buttons, no illustration).
        let toggle = self.sidebar_toggle(active, cx);
        if !has_groups {
            let leading = if rail_shown {
                crate::ui::native::metrics::CONTENT_LEADING
            } else {
                hidden_inset
            };
            // R2-02: while the first sync runs, the 群 may still arrive: the
            // 首页 skeleton, never "还没有加入群" and its create buttons.
            let syncing = matches!(
                self.services.provider.connection(),
                crate::data::ConnectionState::Connecting
            );
            let page = if syncing {
                crate::views::shell::pages::first_sync_page(leading, active, cx)
            } else {
                crate::views::shell::pages::empty_page(leading, active, window, cx)
            };
            return root
                .flex()
                .flex_row()
                .relative()
                .children(rail)
                .child(page)
                .child(toggle);
        }
        let page = nav.page();
        let pane = nav.visible_pane();
        // While the pane slides shut it still draws what it showed.
        let drawn_pane = if pane == RightPane::None && right > 0. {
            self.last_pane.clone()
        } else {
            pane.clone()
        };
        let window_w = window.viewport_size().width;
        let rail_w = if rail_shown {
            crate::views::shell::chrome::sidebar_room(sidebar_w) * left
        } else {
            px(0.)
        };
        // The room beside the page's minimum: the pane shrinks to it (a
        // narrow window, a wide sidebar) and floats only when even its
        // minimum does not fit.
        let room = window_w - rail_w - theme::PAGE_MIN_WIDTH;
        self.columns.right_pane_room = Some(room);
        // A pane takes its own column while the page keeps its minimum;
        // in a window without room for the pane's minimum it floats over the
        // page (level 2). Decided by the room, not the drawn width, so a drag
        // never turns the pane into a float and takes its handle away.
        let floats = room < theme::RIGHT_PANE_MIN;
        // Every pane kind takes the one width the pane was dragged to (D13),
        // narrowed to the room beside the page; a float keeps it whole.
        let full_pane_w = if drawn_pane == RightPane::None {
            px(0.)
        } else if floats {
            self.columns.width(Column::RightPane)
        } else {
            self.columns.drawn_width(Column::RightPane)
        };
        if drawn_pane != RightPane::None
            && cx
                .try_global::<crate::views::columns::RightPaneWidth>()
                .is_none_or(|w| w.0 != full_pane_w)
        {
            cx.set_global(crate::views::columns::RightPaneWidth(full_pane_w));
        }
        let pane_w = full_pane_w * right;
        // v12/fx-shell: one leading content inset. The title starts
        // `CONTENT_LEADING` after the sidebar's trailing edge (where the page
        // column starts), or past the sidebar toggle when the sidebar is
        // hidden. While the sidebar slides, the title moves between its two
        // places.
        let leading = if rail_shown {
            let shown = crate::ui::native::metrics::CONTENT_LEADING;
            shown + (hidden_inset - shown) * (1. - left)
        } else {
            hidden_inset
        };
        let page_el = self
            .pages
            .render(page, &pane, leading, active, &self.services, window, cx);
        let pane_el = if floats || right >= 1. {
            self.panes
                .render(&drawn_pane, full_pane_w, floats, active, window, cx)
                .map(|el| {
                    if right < 1. {
                        div().opacity(right).child(el).into_any_element()
                    } else {
                        el
                    }
                })
        } else {
            // The column clips the pane at its full width while it slides.
            self.panes
                .render(&drawn_pane, full_pane_w, false, active, window, cx)
                .map(|el| {
                    div()
                        .flex_none()
                        .h_full()
                        .w(pane_w)
                        .overflow_hidden()
                        .flex()
                        .child(div().flex_none().w(full_pane_w).h_full().child(el))
                        .into_any_element()
                })
        };
        // The pane's leading edge resizes it.
        let pane_el = match pane_el {
            Some(el) if !floats && right >= 1. => Some(
                div()
                    .relative()
                    .flex_none()
                    .h_full()
                    .flex()
                    .child(el)
                    .child(self.right_pane_handle(cx))
                    .into_any_element(),
            ),
            el => el,
        };
        root.flex()
            .flex_row()
            .relative()
            // A sidebar drag follows the pointer anywhere in the window.
            .when(self.columns.drag.is_some(), |el| {
                el.cursor(gpui::CursorStyle::ResizeLeftRight)
            })
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, _, cx| {
                if this.columns.drag.is_some() && this.columns.drag_to(e.position.x) {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseUpEvent, _, cx| {
                    let reduce = cx.reduce_motion();
                    if this.columns.end_drag(reduce) {
                        cx.notify();
                    }
                }),
            )
            .children(rail)
            .child(page_el)
            .children(pane_el)
            .child(toggle)
            .children(self.lightbox.as_ref().map(|(v, _)| v.clone()))
    }
}

impl RootView {
    /// The provider this window shows.
    pub fn provider(&self) -> Arc<dyn ChatProvider> {
        self.services.provider.clone()
    }

    /// Opens the image viewer over the window at `opening` (files::lightbox).
    pub fn open_lightbox(
        &mut self,
        opening: crate::views::files::lightbox::Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::views::files::lightbox::{Dismiss, Lightbox};
        let services = self.services.clone();
        let viewer = cx.new(|cx| Lightbox::new(&services, opening, window, cx));
        let sub = cx.subscribe(&viewer, |this, _, _: &Dismiss, cx| {
            this.lightbox = None;
            cx.notify();
        });
        self.lightbox = Some((viewer, sub));
        cx.notify();
    }
}

// --- v12/shell ---
impl RootView {
    /// Draws the window as an inactive window (the `window-inactive`
    /// scene): gray selections and `secondary` toolbar symbols (§4).
    pub fn show_inactive(&mut self, cx: &mut Context<Self>) {
        self.show_inactive = true;
        self.rail
            .update(cx, |rail, cx| rail.set_show_inactive(true, cx));
        cx.notify();
    }
}
// --- end v12/shell ---

/// Options of the main window. `focus: false` keeps self-tests from taking focus.
pub fn main_window_options(focus: bool, cx: &App) -> WindowOptions {
    WindowOptions {
        // The app opens where it was closed; self-tests always centred.
        window_bounds: Some(
            focus
                .then(|| crate::views::shell::window_frame::saved(cx))
                .flatten()
                .unwrap_or_else(|| {
                    WindowBounds::Windowed(Bounds::centered(
                        None,
                        size(theme::WINDOW_DEFAULT_WIDTH, theme::WINDOW_DEFAULT_HEIGHT),
                        cx,
                    ))
                }),
        ),
        titlebar: Some(TitlebarOptions {
            title: Some(env!("PRODUCT_NAME").into()),
            // v12/shell: a full-size content view; the traffic lights sit
            // inside the sidebar, on the toolbar row's centre line
            // (NATIVE.md §2).
            appears_transparent: true,
            traffic_light_position: Some(point(theme::TRAFFIC_LIGHTS.0, theme::TRAFFIC_LIGHTS.1)),
        }),
        window_background: WindowBackgroundAppearance::Opaque,
        window_min_size: Some(size(theme::WINDOW_MIN_WIDTH, theme::WINDOW_MIN_HEIGHT)),
        focus,
        show: true,
        ..Default::default()
    }
}

/// Opens the main window with a Root from gpui-component (needed for dialogs,
/// notifications, popovers and inputs).
pub fn open_main_window(
    services: Services,
    focus: bool,
    first_frame: Option<FirstFrameHook>,
    cx: &mut App,
) -> Result<Entity<RootView>, String> {
    let options = main_window_options(focus, cx);
    let (_, view) = gpui_kit::open_window(options, cx, move |window, cx| {
        // The app keeps the rail mode and theme of 设置 → 外观; self-tests
        // (no focus) always draw the defaults.
        if focus {
            let prefs = crate::views::shell::layout::load();
            theme::set_theme_choice(prefs.theme);
            services
                .nav
                .update(cx, |nav, cx| nav.set_rail_mode(prefs.rail_mode, cx));
        }
        let view = cx.new(|cx| RootView::new(services, first_frame, window, cx));
        if focus {
            view.update(cx, |v, cx| {
                v.columns = crate::views::columns::Columns::load();
                cx.observe_window_bounds(window, |_, window, cx| {
                    crate::views::shell::window_frame::note_change(window, cx)
                })
                .detach();
            });
        }
        view
    })
    .map_err(|e| e.to_string())?;
    Ok(view)
}

/// Opens the settings window, or brings the open one to the front.
pub fn open_settings_window(services: Services, cx: &mut App) {
    crate::views::settings::open(services, cx);
}

/// The keys of the views that need no services: Tab through the window's
/// tab stops and the arrow keys of the lists. The screenshot self-test binds
/// them too, so its key scenes press the app's real keys.
pub fn bind_view_keys(cx: &mut App) {
    cx.bind_keys([
        // Tab moves keyboard focus through the window's tab stops (§11);
        // inputs keep their own Tab binding.
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrev, None),
        KeyBinding::new("f6", FocusNextRegion, None),
        KeyBinding::new("shift-f6", FocusPrevRegion, None),
    ]);
    // ⌥Tab on the Mac. Windows keeps Alt+Tab for its own window switcher and
    // never hands it to an app: F6 is the key there, as in every Windows app.
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("alt-tab", FocusNextRegion, None),
        KeyBinding::new("alt-shift-tab", FocusPrevRegion, None),
    ]);
    // Windows' other keys for redo, paste and copy, which its users' hands know
    // beside Ctrl+Y, Ctrl+V and Ctrl+C (the Mac has no such second set).
    #[cfg(not(target_os = "macos"))]
    {
        use gpui_component::input::{Copy, Paste, Redo};
        cx.bind_keys([
            KeyBinding::new("ctrl-shift-z", Redo, Some("Input")),
            KeyBinding::new("shift-insert", Paste, Some("Input")),
            KeyBinding::new("ctrl-insert", Copy, Some("Input")),
            KeyBinding::new("ctrl-insert", Copy, Some("TextView")),
        ]);
    }
    crate::views::topic_list::bind_keys(cx);
    // --- v12/behavior ---
    crate::views::rail::bind_keys(cx);
    crate::views::timeline::bind_keys(cx);
    crate::views::members_page::bind_keys(cx);
    // --- end v12/behavior ---
    crate::views::files::export::bind_keys(cx);
}

/// Key bindings, menus and global actions. Call once after `gpui_kit::init`.
pub fn install_menus_and_actions(services: Services, cx: &mut App) {
    // Windows quits with Alt+F4 and the close button; Ctrl+Q would end the
    // app without a warning.
    #[cfg(target_os = "macos")]
    cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    cx.bind_keys([
        KeyBinding::new(crate::secondary!(","), OpenSettings, None),
        KeyBinding::new(crate::secondary!("alt-i"), ToggleSidePanel, None),
        // ⌃⌘S is the Mac's 显示侧栏; ⇧⌘S stays 另存为 (NATIVE.md §10).
        // Windows has no second command key: Ctrl+Alt+S.
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "ctrl-cmd-s"
            } else {
                "ctrl-alt-s"
            },
            ToggleSidebar,
            None,
        ),
        KeyBinding::new(crate::secondary!("n"), NewTopic, None),
        KeyBinding::new(crate::secondary!(";"), ToggleSideChat, None),
        KeyBinding::new(crate::secondary!("alt-r"), ToggleTopicRail, None),
        KeyBinding::new(crate::secondary!("shift-h"), OpenDesk, None),
        KeyBinding::new(crate::secondary!("shift-m"), OpenMembers, None),
        KeyBinding::new(crate::secondary!("shift-o"), OpenArtifacts, None),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    {
        let services = services.clone();
        cx.on_action(move |_: &ToggleSettings, cx| {
            crate::views::settings::toggle(services.clone(), cx)
        });
    }
    crate::views::admin::install(services.clone(), cx);
    cx.on_action(move |_: &OpenSettings, cx| open_settings_window(services.clone(), cx));
    crate::views::nav::menus::install(cx);
    bind_view_keys(cx);
    // Last, over every default binding: the shortcuts changed in Settings.
    crate::views::settings::apply_saved_shortcuts(cx);
    // --- v12/shell: the accent of System Settings (NATIVE.md §4) ---
    theme::watch_system_accent(cx);
    // --- end v12/shell ---
    crate::ui::motion::watch_reduce_motion(cx);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    /// A 产出 opened from a message stays next to the 话题; the 产出 page goes back to the
    /// 话题 it was opened from, also after switching versions.
    #[gpui::test]
    fn an_artifact_opens_beside_the_topic_and_goes_back_to_it(cx: &mut TestAppContext) {
        let nav = cx.new(|_| Navigation::new());
        let topic = ("g1".to_string(), "t1".to_string());
        nav.update(cx, |n, cx| {
            n.open_topic(topic.0.clone(), topic.1.clone(), cx);
            n.show_artifact("a1".into(), Some(1), cx);
            assert_eq!(n.page(), Page::Topic);
            assert_eq!(n.topic, Some(topic.clone()));
            assert_eq!(
                n.right_pane,
                RightPane::Artifact {
                    id: "a1".into(),
                    version: Some(1)
                }
            );
            // The pane's button to the full page.
            n.open_artifact("a1".into(), Some(1), cx);
            assert_eq!(n.page(), Page::Artifact);
            assert_eq!(n.right_pane, RightPane::None, "not shown twice");
            n.open_artifact("a1".into(), Some(2), cx);
            n.back_from_artifact(cx);
            assert_eq!(n.page(), Page::Topic);
            assert_eq!(n.topic, Some(topic.clone()));
            // Opened from the 产出 list: back goes to the list.
            n.open_artifacts(cx);
            n.open_artifact("a2".into(), None, cx);
            n.back_from_artifact(cx);
            assert_eq!(n.page(), Page::Artifacts);
            // No page open yet (a link from another window): the list.
            n.reset_place(cx);
            n.show_artifact("a3".into(), None, cx);
            assert_eq!(n.page(), Page::Artifact);
            n.back_from_artifact(cx);
            assert_eq!(n.page(), Page::Artifacts);
        });
    }

    /// ⌘[ and ⌘] walk the places the window went through; a new move drops
    /// what lay ahead.
    #[gpui::test]
    fn back_and_forward_walk_the_places_of_the_window(cx: &mut TestAppContext) {
        let nav = cx.new(|_| Navigation::new());
        nav.update(cx, |n, cx| {
            n.open_desk(cx);
            n.open_topic("g1".into(), "t1".into(), cx);
            n.open_message("g2".into(), "t2".into(), "m1".into(), 4, cx);
            assert_eq!(n.topic, Some(("g2".into(), "t2".into())));
            assert_eq!(
                n.previous().and_then(|l| l.topic.clone()),
                Some(("g1".into(), "t1".into()))
            );
            n.go_back(cx);
            assert_eq!(n.topic, Some(("g1".into(), "t1".into())));
            n.go_back(cx);
            assert_eq!(n.page(), Page::Desk);
            n.go_back(cx);
            assert_eq!(n.page(), Page::Desk, "nothing before the first place");
            n.go_forward(cx);
            assert_eq!(n.topic, Some(("g1".into(), "t1".into())));
            n.open_members(None, cx);
            n.go_forward(cx);
            assert_eq!(n.page(), Page::Members, "a new move drops what lay ahead");
            // Another member on 成员 is the same page: one step back leaves it.
            n.open_members(Some("m2".into()), cx);
            n.go_back(cx);
            assert_eq!(n.topic, Some(("g1".into(), "t1".into())));
        });
    }

    /// A walk with ↑↓ through the sidebar is one step of history: ⌘[ goes
    /// back to where it began.
    #[gpui::test]
    fn a_sidebar_walk_goes_back_to_where_it_began(cx: &mut TestAppContext) {
        let nav = cx.new(|_| Navigation::new());
        nav.update(cx, |n, cx| {
            n.open_desk(cx);
            for t in ["t1", "t2", "t3"] {
                n.replace_next();
                n.open_topic("g1".into(), t.into(), cx);
            }
            n.go_back(cx);
            assert_eq!(n.page(), Page::Desk);
            n.go_forward(cx);
            assert_eq!(n.topic, Some(("g1".into(), "t3".into())));
        });
    }

    /// A 群 the person left drops out of the history.
    #[gpui::test]
    fn a_group_left_is_forgotten_by_the_history(cx: &mut TestAppContext) {
        let nav = cx.new(|_| Navigation::new());
        nav.update(cx, |n, cx| {
            n.open_desk(cx);
            n.open_topic("gone".into(), "t1".into(), cx);
            n.open_artifacts(cx);
            n.forget_gone(|g, _| g != "gone");
            n.go_back(cx);
            assert_eq!(n.page(), Page::Desk);
        });
    }

    /// A card or message in the main window finds its navigation: the window's view is the
    /// `gpui_base::Root` around [`RootView`], so a bare `window.root::<RootView>()` finds
    /// nothing and a click on a card's 产出 did nothing.
    #[gpui::test]
    fn the_main_window_root_view_is_found_inside_its_wrapper(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn ChatProvider> = crate::fake::FakeProvider::new();
        let root = std::rc::Rc::new(std::cell::RefCell::new(None));
        let keep = root.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                services.nav.update(cx, |nav, cx| {
                    nav.open_topic("g-dev".into(), "t-api".into(), cx)
                });
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| RootView::new(services, None, window, cx));
                    *keep.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("the window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let view = root.borrow().clone().expect("the root view");
        cx.update(|window, cx| {
            assert!(
                window.root::<RootView>().flatten().is_none(),
                "the wrapper is the root"
            );
            let found = root_view(window, cx).expect("found inside the wrapper");
            assert_eq!(found.entity_id(), view.entity_id());
            // What a click on a card's 产出 does with it: the pane beside the 话题.
            let nav = found.read(cx).services().nav.clone();
            nav.update(cx, |n, cx| n.show_artifact("a1".into(), Some(1), cx));
            assert_eq!(
                nav.read(cx).visible_pane(),
                RightPane::Artifact {
                    id: "a1".into(),
                    version: Some(1)
                }
            );
        });
    }

    /// The first Tab in a fresh signed-in window reaches a control: the
    /// login field that took the focus when the window was made is not
    /// drawn, so the app root takes it back (v15 tail, R1 report).
    #[gpui::test]
    fn the_first_tab_reaches_a_control(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_view_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = crate::fake::FakeProvider::new();
        let root = std::rc::Rc::new(std::cell::RefCell::new(None));
        let keep = root.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| RootView::new(services, None, window, cx));
                    *keep.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("the window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let view = root.borrow().clone().expect("the root view");
        let (app_focus, login) = view.read_with(cx, |v, _| (v.focus.clone(), v.login.clone()));
        cx.update(|window, _| {
            assert!(app_focus.is_focused(window), "the app root holds the focus");
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            assert!(window.focused(cx).is_some(), "Tab focused something");
            assert!(!app_focus.is_focused(window), "Tab left the app root");
            assert!(
                !login.read(cx).has_focus(window, cx),
                "not the hidden login field"
            );
        });
    }

    /// K-10: F6 walks the regions (sidebar, thread, composer) and ⇧F6 walks
    /// back, so a list is one keystroke away.
    #[gpui::test]
    fn f6_jumps_between_regions(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_view_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = crate::fake::FakeProvider::new();
        let root = std::rc::Rc::new(std::cell::RefCell::new(None));
        let keep = root.clone();
        let window = cx
            .update(|cx| {
                let services = Services::new(provider, cx);
                services.nav.update(cx, |nav, cx| {
                    nav.open_topic("g-dev".into(), "t-api".into(), cx)
                });
                cx.open_window(Default::default(), move |window, cx| {
                    let view = cx.new(|cx| RootView::new(services, None, window, cx));
                    *keep.borrow_mut() = Some(view.clone());
                    cx.new(|cx| gpui_base::Root::new(view, window, cx))
                })
            })
            .expect("the window opens");
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let view = root.borrow().clone().expect("the root view");
        let (rail, thread, composer) = view.read_with(cx, |v, cx| {
            (
                v.rail.read(cx).focus_handle(),
                v.timeline.read(cx).focus_handle(),
                v.composer.read(cx).input_focus(cx),
            )
        });
        let at = |h: &FocusHandle, cx: &mut VisualTestContext| {
            cx.update(|window, cx| h.contains_focused(window, cx))
        };
        cx.simulate_keystrokes("f6");
        assert!(at(&rail, cx), "F6 goes to the sidebar first");
        cx.simulate_keystrokes("f6");
        assert!(at(&thread, cx), "then the thread");
        cx.simulate_keystrokes("f6");
        assert!(at(&composer, cx), "then the composer");
        cx.simulate_keystrokes("shift-f6");
        assert!(at(&thread, cx), "shift-F6 goes back");
    }

    /// 1.1.1: a 群 opens its 群聊 (a 话题 page with no inspector); the 群
    /// page with its 话题 lists stays one step away.
    #[gpui::test]
    fn a_group_opens_its_chat(cx: &mut TestAppContext) {
        let nav = cx.new(|_| Navigation::new());
        cx.update(|cx| {
            nav.update(cx, |nav, cx| nav.open_group_chat("g-dev".into(), cx));
            let n = nav.read(cx);
            assert_eq!(n.page(), Page::Topic);
            assert_eq!(n.chat_open().map(String::as_str), Some("g-dev"));
            assert_eq!(n.current_group().as_deref(), Some("g-dev"));
            // The default pane is the inspector; the 群聊 shows none.
            assert_eq!(n.right_pane, RightPane::TopicRail);
            assert_eq!(n.visible_pane(), RightPane::None);
            // 详情 in the 群聊 opens 群资料; a 话题 shows its own 详情.
            nav.update(cx, |nav, cx| nav.toggle_details(cx));
            assert_eq!(nav.read(cx).visible_pane(), RightPane::GroupInfo);
            nav.update(cx, |nav, cx| nav.toggle_details(cx));
            assert_eq!(nav.read(cx).visible_pane(), RightPane::None);
            nav.update(cx, |nav, cx| nav.toggle_details(cx));
            nav.update(cx, |nav, cx| {
                nav.open_topic("g-dev".into(), "t-login".into(), cx)
            });
            assert_eq!(nav.read(cx).visible_pane(), RightPane::TopicRail);
            nav.update(cx, |nav, cx| nav.open_group_chat("g-dev".into(), cx));
            assert_eq!(nav.read(cx).visible_pane(), RightPane::GroupInfo);
            nav.update(cx, |nav, cx| nav.open_group("g-dev".into(), cx));
            assert_eq!(nav.read(cx).page(), Page::Topic, "same place: unchanged");
            // `这个群的话题` in the 群聊's title bar.
            nav.update(cx, |nav, cx| nav.open_group_page("g-dev".into(), cx));
            assert_eq!(nav.read(cx).page(), Page::Group);
            assert!(nav.read(cx).chat_open().is_none());
            nav.update(cx, |nav, cx| {
                nav.open_topic("g-dev".into(), "t-login".into(), cx)
            });
            assert!(nav.read(cx).chat_open().is_none());
            assert_eq!(nav.read(cx).visible_pane(), RightPane::TopicRail);
        });
    }
}
