//! The topic view: header (title, status chip, panel toggle) and the message
//! timeline.
//!
//! The timeline is a GPUI `list` (variable row heights, virtualized, anchored
//! at the bottom, following the tail). GPUI's list keeps the measured height
//! of every row in a sum tree; rows that were not measured yet carry an
//! estimate ([`EST_ROW_HEIGHT`]), and a changed row is remeasured with its old
//! height as the estimate, so edits, acks and streaming keep the scroll
//! position. Message windows are turned into list updates by
//! [`model::diff`].
//!
//! Memory: only a window of the newest messages is held ([`WINDOW`] rows, more
//! while the user reads older ones). Near the top the window grows by
//! [`PAGE`] (from the provider's cache, or with `load_older`); back at the
//! bottom it shrinks to [`WINDOW`] again.
//!
//! Extension points: [`extras`] (content attached to a row) and the row
//! context menu in `timeline/menu.rs`. Quote replies are emitted as
//! [`TimelineEvent::Quote`] for the composer.

pub mod extras;
pub mod find;
mod focus;
mod header;
mod hold;
mod live;
mod menu;
pub(crate) mod model;
pub mod plan;
pub mod preview;
mod resume;
mod row;
// --- v12/fx-topic: Messages-style tapbacks ---
mod tapback;
// --- end v12/fx-topic ---
pub mod selftest;
pub mod v2;

use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FollowMode, InteractiveElement, IntoElement,
    ListAlignment, ListOffset, ListState, ParentElement, Pixels, Render,
    StatefulInteractiveElement as _, Styled, Subscription, Window, div, list, px,
};
use gpui_component::input::TextareaState;

use crate::{
    app::{Changes, Services},
    copy::{fill, timeline as t},
    data::{Change, GroupId, Member, Message, MessageId, SessionState, Topic, TopicId},
    theme::{self, Type as _, space},
    ui::{self, Sym},
};

use model::ListOp;

/// Messages kept in memory while the user is at the bottom.
pub const WINDOW: usize = 100;
/// Messages added to the window when the user nears its top.
pub const PAGE: usize = 100;
/// Grow the window when the first visible row is closer than this to its top.
const LOAD_AHEAD: usize = 30;
/// Height estimate of a row that was not measured yet.
pub const EST_ROW_HEIGHT: Pixels = px(56.);
/// While a message streams, the timeline refreshes at most this often.
const STREAM_REFRESH: Duration = Duration::from_millis(100);

/// Events for other views.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineEvent {
    /// The user chose 回复 on a message (the hover toolbar, or R on the
    /// keyboard row): the composer should quote it (`SendRequest::quote_of`).
    Quote {
        group_id: GroupId,
        topic_id: TopicId,
        message_id: MessageId,
        /// The sender to @ with the quote; `None` for my own messages.
        author_id: Option<crate::data::MemberId>,
    },
    /// The user clicked a sender's avatar: the composer should @ them.
    Mention { member_id: crate::data::MemberId },
    /// 重新编辑 on a message I recalled: the composer gets its text back.
    Reedit {
        group_id: GroupId,
        topic_id: TopicId,
        body: String,
        mentions: Vec<crate::data::MemberId>,
    },
}

/// A message being edited in place.
struct Editing {
    key: String,
    message_id: MessageId,
    input: Entity<TextareaState>,
    _subscription: Subscription,
}

/// Paint times, for the timeline self-test.
#[derive(Default)]
pub struct FrameProbe {
    /// When the timeline finished painting its last frame.
    pub painted: Cell<Option<Instant>>,
}

/// Precomputed per-message metadata kept alongside `messages` so scroll frames
/// never hit the provider, SQLite, local timezone locks, or O(M) member scans.
#[derive(Clone)]
struct RowMeta {
    created_at: crate::data::Millis,
    edited_at: Option<crate::data::Millis>,
    deleted_at: Option<crate::data::Millis>,
    body_len: usize,
    id_non_empty: bool,
    v2_stamp: u64,
    day: Option<chrono::NaiveDate>,
    date_label: gpui::SharedString,
    clock: gpui::SharedString,
    v2_special: Option<v2::Special>,
    starts_rtl: bool,
}

/// Retained Markdown [`gpui_component::text::TextViewState`] for one timeline row
/// so scrolling off-screen and back on-screen never re-parses Markdown or re-runs
/// code syntax highlighting.
struct RetainedBody {
    state: Entity<gpui_component::text::TextViewState>,
    source: gpui::SharedString,
    _sub: Subscription,
}

/// Bounded two-generation LRU (max 256 live `Entity<TextViewState>`s) so local
/// scrolling (±10–15 screens) reuses parsed Markdown states in O(1) without
/// accumulating thousands of live GPUI entities/tasks on 10,000-message topics.
#[derive(Default)]
pub(super) struct BodyStateCache {
    cur: std::collections::HashMap<String, RetainedBody>,
    prev: std::collections::HashMap<String, RetainedBody>,
}

impl BodyStateCache {
    const GEN_CAP: usize = 128;

    fn clear(&mut self) {
        self.cur.clear();
        self.prev.clear();
    }

    #[cfg(test)]
    pub(super) fn entity_id(&self, key: &str) -> Option<gpui::EntityId> {
        self.cur
            .get(key)
            .or_else(|| self.prev.get(key))
            .map(|b| b.state.entity_id())
    }

    fn get_or_promote(&mut self, key: &str) -> Option<&mut RetainedBody> {
        if self.cur.contains_key(key) {
            return self.cur.get_mut(key);
        }
        if let Some((k, v)) = self.prev.remove_entry(key) {
            if self.cur.len() >= Self::GEN_CAP {
                self.prev = std::mem::replace(
                    &mut self.cur,
                    std::collections::HashMap::with_capacity(Self::GEN_CAP),
                );
            }
            return Some(self.cur.entry(k).or_insert(v));
        }
        None
    }

    fn insert(&mut self, key: String, body: RetainedBody) {
        if self.cur.len() >= Self::GEN_CAP {
            self.prev = std::mem::replace(
                &mut self.cur,
                std::collections::HashMap::with_capacity(Self::GEN_CAP),
            );
        }
        self.cur.insert(key, body);
    }
}

pub struct TimelineView {
    services: Services,
    /// Draw the v1 header band (the v2 shell draws its own title bar).
    show_header: bool,
    /// The v2 style of the 话题 page (`timeline/v2.rs`).
    v2: bool,
    open: Option<(GroupId, TopicId)>,
    topic: Option<Topic>,
    open_group: Option<crate::data::GroupSummary>,
    members: Vec<Member>,
    members_by_id: std::collections::HashMap<crate::data::MemberId, Member>,
    mention_targets: std::sync::Arc<[crate::markdown::MentionTarget]>,
    members_gen: u64,
    is_owner: bool,
    me: Option<String>,
    /// Text and mentions of the messages I recalled in this run, by id, for
    /// 重新编辑 (the server keeps none of it).
    recalled: std::collections::HashMap<MessageId, (String, Vec<crate::data::MemberId>)>,
    typing: Vec<String>,
    /// The window in memory, oldest first.
    messages: Vec<Message>,
    /// Parallel 1:1 with `messages`.
    row_meta: Vec<RowMeta>,
    /// Reused across `refresh()` / `grow_window()` by `model::key(m)`.
    row_meta_cache: std::collections::HashMap<String, RowMeta>,
    /// Latest `v2_stamp` computed in `rebuild_row_meta` (checked by `v2_special`).
    v2_stamp: u64,
    /// Bumped on non-streaming topic/message/run changes (not on `grow_window` pagination).
    v2_change_gen: u64,
    /// Retained parsed Markdown states for rows around the viewport.
    body_states: BodyStateCache,
    /// Older messages exist (in the provider, or trimmed from the window).
    has_older: bool,
    /// What the provider returned last time (before trimming).
    provider_len: usize,
    provider_has_older: bool,
    provider_loading: bool,
    /// How many of the newest messages the window holds.
    wanted: usize,
    /// A grow of the window is running; cleared when it lands.
    older_requested: bool,
    /// The first unread message when the topic opened.
    divider_key: Option<String>,
    /// Unread messages when the topic opened (the jump button's count).
    unread_at_open: u32,
    /// The divider was on screen once, so the jump button is gone.
    unread_seen: bool,
    /// Messages that arrived while the user was scrolled up.
    new_below: usize,
    list: ListState,
    /// `(start, end)` of the visible range from the last user scroll.
    visible_range: Rc<Cell<(usize, usize)>>,
    /// Height of the start block's title last frame (one or two lines).
    start_title_h: Rc<Cell<Pixels>>,
    /// How much of row 0 is above the viewport, read before the list lays
    /// out (the list's state is borrowed while it renders rows). Only used
    /// while row 0 is the first row of the topic (the start block).
    start_cut: Pixels,
    /// Highest seq this view already marked read.
    marked_seq: u64,
    last_refresh: Option<Instant>,
    refresh_scheduled: bool,
    editing: Option<Editing>,
    probe: Option<Rc<FrameProbe>>,
    activation: Option<Subscription>,
    /// Search: scroll to a message and highlight it (`timeline/focus.rs`).
    focus: focus::FocusState,
    /// ⌘F: the find bar and its matches (`timeline/find.rs`).
    find: Option<find::FindState>,
    /// The long answers shown whole (`markdown::fold`): opened by the person,
    /// or the target of a search, a reference jump or ⌘F. By row key.
    unfolded: std::collections::HashSet<String>,
    /// Rows a search, ⌘F or a reference jump pointed into: their code fences stay open.
    /// The value says whether something points there now.
    code_open: std::collections::HashMap<String, bool>,
    /// The message row under the pointer (its hover toolbar shows).
    hovered: Option<String>,
    /// Quiet window while the user actively scrolls the wheel/trackpad: rows
    /// passing under a stationary cursor record `pending_hover` without
    /// triggering 60–120 Hz hover-toolbar re-renders mid-scroll.
    scrolling_until: Option<Instant>,
    pending_hover: Option<String>,
    last_mouse_pos: Option<gpui::Point<Pixels>>,
    scroll_hover_task: Option<gpui::Task<()>>,
    /// R2-12, E3: the thread is a Tab stop; ↑↓ move the row whose toolbar
    /// shows (the same toolbar as under the pointer).
    key_focus: gpui::FocusHandle,
    /// The arrow keys set `hovered` (the pointer clears this), and the
    /// thread has the keyboard focus this frame: the row draws the ring.
    keyboard_row: bool,
    key_focused: bool,
    /// The emoji picker is open for this message row: from the hover
    /// toolbar (`false`) or from the add pill under the reactions (`true`).
    reacting: Option<(String, bool)>,
    /// The hover toolbar's 更多 menu is open for this message row: the row
    /// keeps its toolbar (and the menu, anchored to it) while the pointer
    /// travels down into the menu, off the row.
    menu_open: Option<String>,
    /// The pointer is over the hover toolbar's add reaction (`0`) or over
    /// its open picker (`1`); when both clear, `react_leave` closes it.
    react_pointer: [bool; 2],
    react_leave: Option<gpui::Task<()>>,
    /// Bot runs of the open topic, newest first.
    runs: Vec<crate::data::BotRunSummary>,
    /// Runs whose log the thread follows for the live line of their working card.
    live_polls: std::collections::HashSet<String>,
    /// Working runs at the last refresh, rows of runs that just ended (with
    /// the time they ended) and when each run's row first showed
    /// (`timeline/live.rs`).
    live_shown: Vec<crate::data::BotRunSummary>,
    live_leaving: Vec<(crate::data::BotRunSummary, Instant)>,
    live_entered: std::collections::HashMap<String, Instant>,
    /// Opening a topic: its pending rows show without an animation.
    live_quiet: bool,
    /// Messages from others that arrived while the list followed the tail
    /// in the focused window, with the time they arrived: they fade in once
    /// (§12, 120 ms opacity, no rise).
    arrived: std::collections::HashMap<String, Instant>,
    /// The window was the key window at the last render.
    window_active: bool,
    /// Runs whose log this view asked for once (steps and live labels).
    followed_runs: std::collections::HashSet<String>,
    /// Steps rows the user opened.
    open_steps: std::collections::HashSet<String>,
    /// Plan cards the user folded (run ids; `timeline/plan.rs`).
    plan_collapsed: std::collections::HashSet<String>,
    /// A one-second tick runs while a bot works (the elapsed time).
    ticking: bool,
    /// A card was in the rows painted last frame (the header hides the
    /// 等你… label then).
    card_visible: bool,
    /// A card row was drawn since the last render (set by `render_row`).
    card_seen: bool,
    /// The message ids of the card rows painted last frame, and those drawn
    /// since the last render: the pinned banner gives way while the card it
    /// points at is on screen (R2-09).
    cards_shown: std::collections::BTreeSet<String>,
    cards_drawn: std::collections::BTreeSet<String>,
    /// The new-messages divider row was drawn since the last render: it is
    /// on screen, so the jump pill must not show (§8.1, U14).
    divider_painted: bool,
    /// T-01: where each drawn row's own date label sits (`row.rs`), so the
    /// sticky date pill shows only once that label has gone under it.
    date_marks: Rc<std::cell::RefCell<DateMarks>>,
    /// T-15: the row whose own date label the sticky pill stands for this
    /// frame; its divider is not drawn, so no slice of it shows above the
    /// pill.
    sticky_row: Option<String>,
    /// Where each 话题 was left (`timeline/resume.rs`).
    resume: std::collections::HashMap<(GroupId, TopicId), resume::Anchor>,
    /// Renders left before the opened 话题 may move to its first unread
    /// message (`timeline/resume.rs`).
    land_unread: Option<u8>,
    /// A jump to a message came from another place: the pill that goes
    /// back there (its name, and the jump's serial).
    came_from: Option<(String, u64)>,
    _subscriptions: Vec<Subscription>,
}

/// The painted places of the rows and of their own date labels (window
/// space, from the last frame).
#[derive(Default)]
pub(super) struct DateMarks {
    /// Key of the current top visible row (and whether it is the topic start row).
    top_row: Option<(String, bool)>,
    /// The row's top in this frame (its mark paints before its label's).
    row_top: std::collections::HashMap<String, Pixels>,
    /// The middle of the row's own date label, from the row's top.
    label_mid: std::collections::HashMap<String, Pixels>,
}

impl EventEmitter<TimelineEvent> for TimelineView {}

impl TimelineView {
    /// Shows or hides the v1 header band (the v2 shell has its own title bar).
    pub fn set_show_header(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_header != show {
            self.show_header = show;
            cx.notify();
        }
    }

    /// Switches to the v2 style of the 话题 page (`timeline/v2.rs`).
    pub fn set_v2(&mut self, v2: bool, cx: &mut Context<Self>) {
        if self.v2 != v2 {
            self.v2 = v2;
            self.rebuild_row_meta();
            // Rows change height: measure again, but keep the place (a
            // search hit opened before the page switched style).
            let following = self.list.is_following_tail();
            let top = self.list.logical_scroll_top();
            self.list.reset(self.messages.len());
            if following {
                self.list.set_follow_mode(FollowMode::Tail);
            } else {
                self.list.scroll_to(top);
            }
            cx.notify();
        }
    }

    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let refs_hub = crate::views::refs::hub(cx);
        let subscriptions = vec![
            // 引用了 n 处 opened or folded: that row has a new height.
            cx.subscribe(
                &refs_hub,
                |this, _, event: &crate::views::refs::RefsEvent, cx| {
                    if let crate::views::refs::RefsEvent::SentRefsToggled(key) = event {
                        this.remeasure_key(key);
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(&services.hub, |this, _, changes: &Changes, cx| {
                let Some((g, tid)) = this.open.clone() else {
                    return;
                };
                // Back online: a page of older messages asked for while the
                // connection was down was not sent. Ask again on the next draw.
                if this.older_requested
                    && !this.provider_loading
                    && changes.any(|c| matches!(c, Change::Connection))
                    && matches!(
                        this.services.provider.connection(),
                        crate::data::ConnectionState::Online
                    )
                {
                    this.older_requested = false;
                    cx.notify();
                }
                let full = changes.any(|c| match c {
                    Change::Messages { group_id, topic_id }
                    | Change::Artifacts { group_id, topic_id }
                    | Change::Runs { group_id, topic_id } => *group_id == g && *topic_id == tid,
                    Change::Topics { group_id } => *group_id == g,
                    // Connection: a message waiting to send shows whether it can.
                    Change::Members | Change::Session | Change::Groups | Change::Connection => true,
                    _ => false,
                });
                if full {
                    let streaming = this.messages.iter().rev().any(|m| m.streaming);
                    if !streaming
                        && changes.any(|c| {
                            matches!(
                                c,
                                Change::Messages { .. }
                                    | Change::Topics { .. }
                                    | Change::Runs { .. }
                            )
                        })
                    {
                        this.v2_change_gen = this.v2_change_gen.wrapping_add(1);
                    }
                    this.on_changes(cx);
                    return;
                }
                let mut notify = false;
                if changes.any(|c| {
                    matches!(
                        c,
                        Change::Typing {
                            group_id,
                            topic_id
                        } if *group_id == g && *topic_id == tid
                    )
                }) {
                    this.typing = this.services.provider.typing(&g, &tid);
                    notify = true;
                }
                if changes.any(|c| match c {
                    Change::RunLog { run_id } => {
                        this.runs.iter().any(|r| r.id == *run_id)
                            || this.open_steps.contains(run_id)
                    }
                    _ => false,
                }) {
                    this.track_live(this.live_quiet, cx);
                    notify = true;
                }
                if notify {
                    cx.notify();
                }
            }),
            cx.observe(&services.nav, |this, nav, cx| {
                let open = nav.read(cx).topic.clone();
                if open != this.open {
                    this.open_topic(open, cx);
                }
                let request = nav.read(cx).focus.clone();
                this.on_focus_request(request, cx);
                cx.notify();
            }),
        ];
        // Top-aligned and following the tail: a long 话题 opens at its
        // newest message, a short one reads from its start block at the top
        // (no blank band above it).
        let list = ListState::new(0, ListAlignment::Top, px(800.));
        list.set_follow_mode(FollowMode::Tail);
        let visible_range: Rc<Cell<(usize, usize)>> = Rc::default();
        let range_cell = visible_range.clone();
        let weak = cx.weak_entity();
        list.set_scroll_handler(move |event, _, cx| {
            let r = (event.visible_range.start, event.visible_range.end);
            range_cell.set(r);
            let _ = weak.update(cx, |this, cx| this.note_user_scroll(r, cx));
        });
        let mut this = Self {
            services,
            show_header: true,
            v2: false,
            open: None,
            topic: None,
            open_group: None,
            members: Vec::new(),
            members_by_id: Default::default(),
            mention_targets: std::sync::Arc::from([]),
            members_gen: 1,
            is_owner: false,
            me: None,
            recalled: Default::default(),
            typing: Vec::new(),
            messages: Vec::new(),
            row_meta: Vec::new(),
            row_meta_cache: Default::default(),
            v2_stamp: 0,
            v2_change_gen: 0,
            body_states: Default::default(),
            has_older: false,
            provider_len: 0,
            provider_has_older: false,
            provider_loading: false,
            wanted: WINDOW,
            older_requested: false,
            divider_key: None,
            unread_at_open: 0,
            unread_seen: false,
            new_below: 0,
            list,
            visible_range,
            start_title_h: Rc::new(Cell::new(theme::type_scale::DISPLAY.1)),
            start_cut: px(0.),
            marked_seq: 0,
            last_refresh: None,
            refresh_scheduled: false,
            editing: None,
            probe: None,
            activation: None,
            focus: focus::FocusState::default(),
            find: None,
            unfolded: Default::default(),
            code_open: Default::default(),
            hovered: None,
            scrolling_until: None,
            pending_hover: None,
            last_mouse_pos: None,
            scroll_hover_task: None,
            key_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            keyboard_row: false,
            key_focused: false,
            reacting: None,
            menu_open: None,
            react_pointer: [false; 2],
            react_leave: None,
            runs: Vec::new(),
            live_polls: Default::default(),
            live_shown: Vec::new(),
            live_leaving: Vec::new(),
            live_entered: Default::default(),
            live_quiet: false,
            arrived: Default::default(),
            window_active: false,
            followed_runs: Default::default(),
            open_steps: Default::default(),
            plan_collapsed: Default::default(),
            ticking: false,
            card_visible: false,
            card_seen: false,
            cards_shown: Default::default(),
            cards_drawn: Default::default(),
            divider_painted: false,
            date_marks: Default::default(),
            sticky_row: None,
            resume: Default::default(),
            land_unread: None,
            came_from: None,
            _subscriptions: subscriptions,
        };
        let open = this.services.nav.read(cx).topic.clone();
        this.open_topic(open, cx);
        let request = this.services.nav.read(cx).focus.clone();
        this.on_focus_request(request, cx);
        this
    }

    /// Number of messages in the window (for self-tests).
    pub fn message_count(&self) -> usize {
        self.messages.len()
    }

    fn open_topic(&mut self, open: Option<(GroupId, TopicId)>, cx: &mut Context<Self>) {
        // Hold enough messages that the first unread one is in the window
        // (up to the most the window keeps while following the tail).
        let unread = open
            .as_ref()
            .and_then(|(g, t)| self.services.provider.topic(g, t))
            .map_or(0, |t| t.unread);
        self.remember_place();
        self.open = open;
        self.messages.clear();
        self.row_meta.clear();
        self.row_meta_cache.clear();
        self.body_states.clear();
        self.list.reset(0);
        self.list.set_follow_mode(FollowMode::Tail);
        self.visible_range.set((0, 0));
        self.wanted = (unread as usize + 10).clamp(WINDOW, WINDOW + PAGE);
        if let Some(wanted) = self.resume_wanted() {
            self.wanted = self.wanted.max(wanted);
        }
        self.has_older = false;
        self.provider_len = 0;
        self.provider_has_older = false;
        self.provider_loading = false;
        self.older_requested = false;
        self.new_below = 0;
        self.marked_seq = 0;
        self.editing = None;
        self.hovered = None;
        self.scrolling_until = None;
        self.pending_hover = None;
        self.scroll_hover_task = None;
        self.open_steps.clear();
        *self.date_marks.borrow_mut() = DateMarks::default();
        self.focus.clear();
        self.reset_live();
        self.live_quiet = true;
        self.refresh(cx);
        self.live_quiet = false;
        let me = self.me.clone();
        let read_seq = self
            .open
            .as_ref()
            .and_then(|(g, t)| self.services.provider.topic_read_seq(g, t));
        self.divider_key = self.topic.as_ref().and_then(|topic| match read_seq {
            Some(seq) if topic.unread > 0 => {
                model::first_unread_after(&self.messages, seq, self.has_older, me.as_deref())
            }
            Some(_) => None,
            None => model::first_unread_key(&self.messages, topic.unread, me.as_deref()),
        });
        self.unread_at_open = self.topic.as_ref().map_or(0, |t| t.unread);
        self.unread_seen = self.divider_key.is_none();
        // Back where the person left it; else the first unread message
        // when it is more than a screen up.
        self.land_unread = None;
        self.came_from = None;
        if !self.restore_place() {
            self.plan_unread_landing();
        }
    }

    /// Scrolls so the first unread message (the divider) is at the top.
    fn jump_to_first_unread(&mut self) {
        if let Some(ix) = self.divider_key.as_deref().and_then(|k| self.row_index(k)) {
            self.list.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
        }
        self.unread_seen = true;
    }

    /// The divider is above the visible rows (the jump button shows).
    fn first_unread_above(&mut self) -> bool {
        if self.unread_seen {
            return false;
        }
        let Some(ix) = self.divider_key.as_deref().and_then(|k| self.row_index(k)) else {
            self.unread_seen = true;
            return false;
        };
        match self.list.item_is_above_viewport(ix) {
            Some(true) => true,
            Some(false) => {
                self.unread_seen = true;
                false
            }
            None => false,
        }
    }

    /// A provider change for this topic: refresh now, or within
    /// [`STREAM_REFRESH`] while a message streams.
    fn on_changes(&mut self, cx: &mut Context<Self>) {
        let streaming = self.messages.iter().rev().any(|m| m.streaming);
        if streaming && let Some(last) = self.last_refresh {
            let since = last.elapsed();
            if since < STREAM_REFRESH {
                if !self.refresh_scheduled {
                    self.refresh_scheduled = true;
                    let wait = STREAM_REFRESH - since;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |this, cx| {
                            this.refresh_scheduled = false;
                            this.refresh(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                }
                return;
            }
        }
        self.refresh(cx);
        cx.notify();
    }

    /// Re-reads the snapshot of the open topic and updates the list in place.
    fn refresh(&mut self, _cx: &mut Context<Self>) {
        self.last_refresh = Some(Instant::now());
        let p = self.services.provider.clone();
        let Some((g, tid)) = self.open.clone() else {
            self.topic = None;
            self.open_group = None;
            self.messages.clear();
            self.row_meta.clear();
            self.row_meta_cache.clear();
            self.body_states.clear();
            self.list.reset(0);
            return;
        };
        let (new_me, is_owner) = match p.session() {
            SessionState::SignedIn { me, .. } => {
                (Some(me.id), me.level == crate::data::MemberLevel::Owner)
            }
            _ => (None, false),
        };
        self.is_owner = is_owner;
        let new_members = p.members();
        if new_me != self.me || new_members != self.members {
            self.me = new_me;
            self.mention_targets = std::sync::Arc::from(crate::markdown::mention_targets(
                &new_members,
                self.me.as_deref(),
            ));
            self.members_by_id = new_members
                .iter()
                .map(|m| (m.id.clone(), m.clone()))
                .collect();
            self.members = new_members;
            self.members_gen = self.members_gen.wrapping_add(1);
        }
        self.topic = crate::data::topic_or_chat(p.as_ref(), &g, &tid);
        self.open_group = p.groups().into_iter().find(|grp| grp.id == g);
        self.typing = p.typing(&g, &tid);
        self.runs = p.runs(&g, &tid);
        for run in &self.runs {
            if self.followed_runs.insert(run.id.clone()) {
                p.follow_run(&run.id);
            }
        }

        let following = self.list.is_following_tail();
        let window = p.messages(&g, &tid, self.wanted);
        let was_loading = self.provider_loading;
        self.provider_len = window.messages.len();
        self.provider_has_older = window.has_older;
        self.provider_loading = window.loading_older;
        let mut messages = window.messages;
        let mut has_older = window.has_older;
        if messages.len() > self.wanted {
            messages.drain(..messages.len() - self.wanted);
            has_older = true;
        }

        let old_first = self.messages.first().map(|m| model::key(m).to_string());
        let appended = model::appended(&self.messages, &messages);
        let me_owned = self.me.clone();
        let me = me_owned.as_deref();
        let mine_appended = messages[messages.len() - appended..]
            .iter()
            .any(|m| Some(m.author_id.as_str()) == me);
        let others_appended = messages[messages.len() - appended..]
            .iter()
            .filter(|m| Some(m.author_id.as_str()) != me)
            .count();
        let ops = model::diff(&self.messages, &messages);
        let (prefix, suffix) = if self.messages.is_empty() || messages.is_empty() {
            (0, 0)
        } else {
            let max = self.messages.len().min(messages.len());
            let pfx = self
                .messages
                .iter()
                .zip(&messages)
                .take_while(|(a, b)| model::key(a) == model::key(b))
                .count();
            let sfx = self
                .messages
                .iter()
                .rev()
                .zip(messages.iter().rev())
                .take(max - pfx)
                .take_while(|(a, b)| model::key(a) == model::key(b))
                .count();
            (pfx, sfx)
        };
        let old_len = self.messages.len();
        let old_meta = std::mem::take(&mut self.row_meta);
        let grew_at_top =
            old_first.is_some() && messages.first().map(model::key) != old_first.as_deref();
        self.messages = messages;
        self.rebuild_row_meta();
        self.apply(&ops);
        if old_meta.len() == old_len && (prefix > 0 || suffix > 0) {
            let new_len = self.messages.len();
            for (ix, old) in old_meta.iter().enumerate().take(prefix) {
                if old.v2_special != self.row_meta[ix].v2_special {
                    self.list.remeasure_items(ix..(ix + 2).min(new_len));
                }
            }
            let new_suffix_start = new_len - suffix;
            for j in 0..suffix {
                let (o, n) = (old_len - suffix + j, new_suffix_start + j);
                if old_meta[o].v2_special != self.row_meta[n].v2_special {
                    self.list.remeasure_items(n..(n + 2).min(new_len));
                }
            }
        }
        // Row 0 draws the start block, or the older-messages skeleton while
        // they load: measure it again when either changes.
        if (self.has_older != has_older || was_loading != self.provider_loading)
            && !self.messages.is_empty()
        {
            self.list.remeasure_items(0..1);
        }
        self.has_older = has_older;
        if grew_at_top || !has_older || (was_loading && !self.provider_loading) {
            self.older_requested = false;
        }

        // New messages from others fade in while the person looks at the
        // end of the topic; not a batch of more than 3 and not in a window
        // in the background (§12).
        self.arrived
            .retain(|_, at| at.elapsed() < theme::motion::FAST * 4);
        if following && self.window_active && (1..=3).contains(&others_appended) {
            let now = Instant::now();
            for m in &self.messages[self.messages.len() - appended..] {
                if Some(m.author_id.as_str()) != me {
                    self.arrived.insert(model::key(m).to_string(), now);
                }
            }
        }
        if mine_appended {
            // My own new message: show it.
            self.jump_to_latest();
        } else if !following && appended > 0 {
            self.new_below += others_appended;
            // Keep what the user reads in the window.
            self.wanted += appended;
        }
        if let Some(editing) = &self.editing
            && !self
                .messages
                .iter()
                .any(|m| model::key(m) == editing.key && m.deleted_at.is_none())
        {
            self.editing = None;
        }
        self.refresh_find();
        self.track_live(self.live_quiet, _cx);
        self.continue_focus(_cx);
    }

    fn rebuild_row_meta(&mut self) {
        use std::hash::{Hash, Hasher};
        let (decisions, v2_stamp) = if self.v2
            && let Some((g, tid)) = &self.open
        {
            let decs = self.services.provider.topic_decisions(g, tid);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            true.hash(&mut h);
            self.members_gen.hash(&mut h);
            self.v2_change_gen.hash(&mut h);
            for d in &decs {
                d.id.hash(&mut h);
                d.by.hash(&mut h);
                d.at.hash(&mut h);
                d.text.hash(&mut h);
            }
            for r in &self.runs {
                r.id.hash(&mut h);
                r.bot_id.hash(&mut h);
                r.status.hash(&mut h);
                r.ended_at.hash(&mut h);
            }
            if let Some(ch) = self.services.provider.topic_changes(g, tid) {
                ch.number.hash(&mut h);
                ch.additions.hash(&mut h);
                ch.deletions.hash(&mut h);
                ch.files.hash(&mut h);
                ch.checks_passed.hash(&mut h);
                ch.checks_total.hash(&mut h);
                ch.state.hash(&mut h);
            }
            (decs, h.finish().max(1))
        } else {
            (Vec::new(), 0)
        };
        self.v2_stamp = v2_stamp;
        let mut next = Vec::with_capacity(self.messages.len());
        for m in &self.messages {
            let k = model::key(m);
            let cached = self.row_meta_cache.get(k);
            let (day, date_label, clock) = match cached {
                Some(c) if c.created_at == m.created_at => {
                    (c.day, c.date_label.clone(), c.clock.clone())
                }
                _ => {
                    let day = model::local_day(m.created_at);
                    (
                        day,
                        gpui::SharedString::from(v2::date_label_for_day(day)),
                        gpui::SharedString::from(model::clock(m.created_at)),
                    )
                }
            };
            let same_body = cached.is_some_and(|c| {
                c.created_at == m.created_at
                    && c.edited_at == m.edited_at
                    && c.deleted_at == m.deleted_at
                    && c.body_len == m.body.len()
                    && c.id_non_empty == !m.id.is_empty()
                    && !m.streaming
            });
            let starts_rtl = match cached {
                Some(c) if same_body => c.starts_rtl,
                _ => crate::markdown::starts_rtl(&m.body),
            };
            let v2_special = if !self.v2 {
                None
            } else if let Some(c) = cached.filter(|c| same_body && c.v2_stamp == v2_stamp) {
                c.v2_special.clone()
            } else {
                self.compute_v2_special(m, &decisions)
            };
            let meta = RowMeta {
                created_at: m.created_at,
                edited_at: m.edited_at,
                deleted_at: m.deleted_at,
                body_len: m.body.len(),
                id_non_empty: !m.id.is_empty(),
                v2_stamp,
                day,
                date_label,
                clock,
                v2_special,
                starts_rtl,
            };
            if self.row_meta_cache.len() < 12_000 || self.row_meta_cache.contains_key(k) {
                self.row_meta_cache.insert(k.to_string(), meta.clone());
            }
            next.push(meta);
        }
        if self.row_meta_cache.len() > 2 * self.messages.len().max(WINDOW) {
            self.row_meta_cache.clear();
            for (m, meta) in self.messages.iter().zip(&next) {
                self.row_meta_cache
                    .insert(model::key(m).to_string(), meta.clone());
            }
        }
        self.row_meta = next;
    }

    pub(super) fn body_state_for(
        &mut self,
        slot_key: &str,
        row_key: &str,
        source: &gpui::SharedString,
        cx: &mut Context<Self>,
    ) -> Entity<gpui_component::text::TextViewState> {
        use gpui::AppContext as _;
        if let Some(entry) = self.body_states.get_or_promote(slot_key) {
            let same = (entry.source.as_ptr() == source.as_ptr()
                && entry.source.len() == source.len())
                || entry.source == *source;
            if !same {
                entry.source = source.clone();
                let state = entry.state.clone();
                state.update(cx, |s, cx| s.set_text(source.as_str(), cx));
                return state;
            }
            return entry.state.clone();
        }
        let initial = source.clone();
        let state = cx.new(|cx| {
            gpui_component::text::TextViewState::markdown(initial.as_str(), cx).selectable(true)
        });
        let doc_sig = |s: &gpui_component::text::TextViewState| {
            let rt = s.rendered_text();
            (
                s.list_state().item_count(),
                rt.source().as_ptr() as usize,
                rt.source().len(),
            )
        };
        let last_doc = Cell::new(doc_sig(state.read(cx)));
        let key_owned = row_key.to_string();
        let sub = cx.observe(&state, move |this, s, cx| {
            let sig = doc_sig(s.read(cx));
            if sig != last_doc.replace(sig) {
                this.remeasure_key(&key_owned);
                cx.notify();
            }
        });
        self.body_states.insert(
            slot_key.to_string(),
            RetainedBody {
                state: state.clone(),
                source: source.clone(),
                _sub: sub,
            },
        );
        state
    }

    fn apply(&self, ops: &[ListOp]) {
        let mut estimate = false;
        for op in ops {
            match op {
                ListOp::Reset(count) => {
                    self.list.reset(*count);
                    estimate = true;
                }
                ListOp::Splice { range, count } => {
                    self.list.splice(range.clone(), *count);
                    estimate |= *count > 1;
                }
                ListOp::Remeasure(ix) => self.list.remeasure_items(*ix..*ix + 1),
            }
        }
        if estimate {
            // Rows not measured yet get a non-zero height estimate.
            let _ = self.list.clone().with_uniform_item_height(EST_ROW_HEIGHT);
        }
    }

    fn jump_to_latest(&mut self) {
        self.new_below = 0;
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
    }

    /// Grows the window by one page (from the cache, or by asking the
    /// provider for the page before it).
    fn grow_window(&mut self, cx: &mut Context<Self>) {
        self.wanted += PAGE;
        if self.provider_len < self.wanted
            && self.provider_has_older
            && !self.provider_loading
            && let Some((g, t)) = &self.open
        {
            self.services.provider.load_older(g, t);
        }
        self.refresh(cx);
        cx.notify();
    }

    /// Back at the bottom: drop the old rows the user scrolled through.
    fn shrink_window(&mut self, cx: &mut Context<Self>) {
        if self.wanted > WINDOW && self.list.is_following_tail() {
            self.wanted = WINDOW;
            self.refresh(cx);
            cx.notify();
        }
    }

    /// Work that depends on where the list is scrolled: grow or shrink the
    /// window, reset the new-message count, mark read.
    fn after_scroll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.messages.is_empty() {
            return;
        }
        let following = self.list.is_following_tail();
        let top = self.list.logical_scroll_top().item_ix;
        if self.has_older && !self.older_requested && top < LOAD_AHEAD && !following
            || self.has_older && !self.older_requested && self.messages.len() < LOAD_AHEAD
        {
            self.older_requested = true;
            cx.defer_in(window, |this, _, cx| this.grow_window(cx));
        }
        if following {
            self.new_below = 0;
            if self.wanted > WINDOW && self.messages.len() > WINDOW + PAGE {
                cx.defer_in(window, |this, _, cx| this.shrink_window(cx));
            }
        }
        self.mark_read(following, window);
    }

    /// Marks read up to the newest visible message while the window is active.
    fn mark_read(&mut self, following: bool, window: &Window) {
        let (Some((g, tid)), Some(topic)) = (&self.open, &self.topic) else {
            return;
        };
        if topic.unread == 0 || !window.is_window_active() {
            return;
        }
        let seq = if following {
            topic.last_seq
        } else {
            let end = self.visible_range.get().1.min(self.messages.len());
            self.messages[..end]
                .iter()
                .map(|m| m.created_seq)
                .max()
                .unwrap_or(0)
        };
        if seq > self.marked_seq {
            self.marked_seq = seq;
            self.services.provider.mark_read(g, tid, seq);
        }
    }

    fn quote(&mut self, message: &Message, cx: &mut Context<Self>) {
        cx.emit(TimelineEvent::Quote {
            group_id: message.group_id.clone(),
            topic_id: message.topic_id.clone(),
            message_id: message.id.clone(),
            author_id: (self.me.as_deref() != Some(message.author_id.as_str()))
                .then(|| message.author_id.clone()),
        });
    }

    pub(super) fn message_by_key(&self, key: &str) -> Option<&Message> {
        self.row_index(key).and_then(|ix| self.messages.get(ix))
    }

    pub(super) fn quote_by_key(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(ix) = self.row_index(key) else {
            return;
        };
        let message = &self.messages[ix];
        cx.emit(TimelineEvent::Quote {
            group_id: message.group_id.clone(),
            topic_id: message.topic_id.clone(),
            message_id: message.id.clone(),
            author_id: (self.me.as_deref() != Some(message.author_id.as_str()))
                .then(|| message.author_id.clone()),
        });
    }

    pub(super) fn is_scrolling(&self, cx: &App) -> bool {
        self.scrolling_until
            .is_some_and(|until| cx.background_executor().now() < until)
    }

    fn key_in_range(&self, key: &str, range: (usize, usize)) -> bool {
        self.row_index(key)
            .is_some_and(|ix| (range.0..range.1).contains(&ix))
    }

    fn note_user_scroll(&mut self, visible: (usize, usize), cx: &mut Context<Self>) {
        const SCROLL_HOVER_QUIET: Duration = Duration::from_millis(120);
        // NOTE: Called from inside `ListState`'s `scroll_handler` while `ListState`
        // holds a mutable borrow on its inner `RefCell`. Never touch `self.list` here.
        let now = cx.background_executor().now();
        self.scrolling_until = Some(now + SCROLL_HOVER_QUIET);
        if self
            .pending_hover
            .as_deref()
            .is_some_and(|k| !self.key_in_range(k, visible))
        {
            self.pending_hover = None;
        }
        if !self.keyboard_row
            && self.menu_open.is_none()
            && self.reacting.is_none()
            && let Some(cur) = self.hovered.take()
        {
            if self.pending_hover.is_none() && self.key_in_range(&cur, visible) {
                self.pending_hover = Some(cur);
            }
            cx.notify();
        }
        if self.scroll_hover_task.is_none() {
            self.scroll_hover_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    let wait = this.read_with(cx, |this, cx| {
                        this.scrolling_until.and_then(|until| {
                            let now = cx.background_executor().now();
                            (now < until).then(|| until - now)
                        })
                    });
                    match wait {
                        Ok(Some(d)) => cx.background_executor().timer(d).await,
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
                let _ = this.update(cx, |this, cx| {
                    this.scrolling_until = None;
                    this.scroll_hover_task = None;
                    if !this.keyboard_row && this.menu_open.is_none() && this.reacting.is_none() {
                        let visible = this.visible_range.get();
                        let next = this
                            .pending_hover
                            .take()
                            .filter(|k| visible == (0, 0) || this.key_in_range(k, visible));
                        if this.hovered != next {
                            this.hovered = next;
                            cx.notify();
                        }
                    }
                });
            }));
        }
    }

    fn note_pointer_move(&mut self, pos: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let moved = self
            .last_mouse_pos
            .is_some_and(|p| (p.x - pos.x).abs() + (p.y - pos.y).abs() > px(1.));
        self.last_mouse_pos = Some(pos);
        if moved && self.scrolling_until.take().is_some() {
            self.scroll_hover_task = None;
            let visible = self.visible_range.get();
            if !self.keyboard_row
                && self.menu_open.is_none()
                && self.reacting.is_none()
                && let Some(next) = self
                    .pending_hover
                    .take()
                    .filter(|k| visible == (0, 0) || self.key_in_range(k, visible))
                && self.hovered.as_ref() != Some(&next)
            {
                self.hovered = Some(next);
                cx.notify();
            }
        }
    }

    /// Asks the composer to @ `member_id` (a click on their avatar).
    fn mention(&mut self, member_id: &str, cx: &mut Context<Self>) {
        if self.me.as_deref() == Some(member_id) {
            return;
        }
        cx.emit(TimelineEvent::Mention {
            member_id: member_id.to_string(),
        });
    }

    /// 撤回 one of my messages, keeping its text for 重新编辑.
    pub(super) fn recall(&mut self, message: &Message, cx: &mut Context<Self>) {
        if !self.can_recall(message) {
            return;
        }
        self.recalled.insert(
            message.id.clone(),
            (message.body.clone(), message.mentions.clone()),
        );
        self.services
            .provider
            .delete(&message.group_id, &message.id);
        cx.notify();
    }

    /// 重新编辑: hands the text of a message I recalled back to the composer.
    pub(super) fn reedit(&mut self, message: &Message, cx: &mut Context<Self>) {
        let Some((body, mentions)) = self.recalled.get(&message.id).cloned() else {
            return;
        };
        cx.emit(TimelineEvent::Reedit {
            group_id: message.group_id.clone(),
            topic_id: message.topic_id.clone(),
            body,
            mentions,
        });
    }

    /// The text of a message I recalled in this run can be edited again.
    pub(super) fn can_reedit(&self, message: &Message) -> bool {
        message.deleted_at.is_some() && self.recalled.contains_key(&message.id)
    }

    /// R on the keyboard row: reply to it. Returns true when it did.
    fn reply_to_keyboard_row(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.keyboard_row {
            return false;
        }
        let Some(message) = self
            .hovered
            .as_deref()
            .and_then(|k| self.row_index(k))
            .map(|ix| self.messages[ix].clone())
        else {
            return false;
        };
        let replyable = !message.id.is_empty() && message.deleted_at.is_none();
        if replyable {
            self.quote(&message, cx);
        }
        replyable
    }

    fn row_index(&self, key: &str) -> Option<usize> {
        self.messages.iter().rposition(|m| model::key(m) == key)
    }

    fn remeasure_key(&self, key: &str) {
        if let Some(ix) = self.row_index(key) {
            self.list.remeasure_items(ix..ix + 1);
        }
    }

    /// In the v2 style, `el` (drawn 24 pt from the edges) sits in the
    /// centered 720 pt column of the 话题 page.
    fn v2_column(&self, el: AnyElement) -> AnyElement {
        if !self.v2 {
            return el;
        }
        // `el` (the typing line) starts its text 38 pt in; move it so the
        // text lines up with message text: the shared leading inset, the
        // 28 pt avatar and the 12 pt gap.
        div()
            .w_full()
            .relative()
            .left(v2::LEADING + v2::GUTTER + space::S12 - theme::CONTENT_GUTTER - space::S14)
            .pr(v2::SIDE - theme::CONTENT_GUTTER)
            .child(
                div()
                    .w_full()
                    .max_w(v2::COLUMN + theme::CONTENT_GUTTER * 2.)
                    .child(el),
            )
            .into_any_element()
    }

    fn probe_element(&self) -> Option<AnyElement> {
        self.probe
            .clone()
            .map(|p| selftest::PaintProbe(p).into_any_element())
    }
}

/// The key context of the thread.
const KEY_CONTEXT: &str = "Timeline";

/// ↑↓ in a focused thread (call once at start-up). R on the row they
/// reached replies to it (`on_key_down` in render, so it never takes an "r"
/// typed in the in-place editor).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("up", crate::views::rail::SelectPrevious, Some(KEY_CONTEXT)),
        gpui::KeyBinding::new("down", crate::views::rail::SelectNext, Some(KEY_CONTEXT)),
    ]);
}

impl TimelineView {
    /// Moves the keyboard row `step` rows (from the newest when none is
    /// set): it gets the hover band and the message toolbar, whose buttons
    /// Tab then reaches.
    fn move_keyboard_row(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(last) = self.messages.len().checked_sub(1) else {
            return;
        };
        let current = self
            .hovered
            .as_deref()
            .and_then(|k| self.messages.iter().position(|m| model::key(m) == k));
        let ix = match current {
            Some(i) => i.saturating_add_signed(step).min(last),
            None => last,
        };
        let key = model::key(&self.messages[ix]).to_string();
        if self.hovered.as_deref() != Some(key.as_str()) || !self.keyboard_row {
            // The row's look changes: measure it again (the list caches it).
            if let Some(old) = current {
                self.list.remeasure_items(old..old + 1);
            }
            self.list.remeasure_items(ix..ix + 1);
        }
        self.hovered = Some(key);
        self.keyboard_row = true;
        self.list.scroll_to_reveal_item(ix);
        cx.notify();
    }

    /// The card of message `id` was on screen in the last frame.
    pub fn shows_card(&self, id: &str) -> bool {
        self.cards_shown.contains(id)
    }

    /// The message ids of the card rows painted last frame.
    pub fn cards_on_screen(&self) -> impl Iterator<Item = &str> {
        self.cards_shown.iter().map(String::as_str)
    }

    /// Set of card message ids painted last frame (for `TopicPage` change detection).
    pub fn cards_shown_set(&self) -> &std::collections::BTreeSet<String> {
        &self.cards_shown
    }
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.activation.is_none() {
            self.activation = Some(cx.observe_window_activation(window, |_, _, cx| cx.notify()));
        }
        self.window_active = window.is_window_active();
        self.key_focused = self.key_focus.is_focused(window);
        let colors = theme::colors(cx);
        let Some(topic) = self.topic.clone() else {
            return div()
                .size_full()
                .flex()
                .flex_col()
                .bg(colors.content)
                .child(ui::header_band(cx).child(ui::toolbar_band("topic-toolbar-empty")))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(theme::CONTENT_GUTTER)
                        .t_body()
                        .text_color(colors.text_2)
                        .child(t::SELECT_TOPIC),
                )
                .children(self.probe_element())
                .into_any_element();
        };
        self.after_scroll(window, cx);
        self.place_revealed(cx);
        self.keep_ticking(cx);
        // The list lays out after the header: when what it painted changes
        // whether a card is on screen, draw the header again.
        // The divider row drawn last frame is on screen: the unread
        // messages are seen, and the jump pill goes (or never shows).
        let divider_drawn = std::mem::take(&mut self.divider_painted);
        self.land_on_unread(divider_drawn, window);
        if divider_drawn && !self.unread_seen {
            self.unread_seen = true;
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
        let shown = std::mem::take(&mut self.cards_drawn);
        if shown != self.cards_shown {
            self.cards_shown = shown;
            cx.defer_in(window, |_, _, cx| cx.notify());
        }
        let card_visible = std::mem::take(&mut self.card_seen);
        if card_visible != self.card_visible {
            self.card_visible = card_visible;
            if self.show_header {
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
        }

        // The content's scroll offset in pixels (also right while the list
        // follows the tail, when its logical top is past the last row).
        self.start_cut = -self.list.scroll_px_offset_for_scrollbar().y;
        if self.v2 {
            let top = self.list.logical_scroll_top();
            let top_row = self.messages.get(top.item_ix).map(|m| {
                (
                    model::key(m).to_string(),
                    top.item_ix == 0 && !self.has_older,
                )
            });
            let mut marks = self.date_marks.borrow_mut();
            if marks.row_top.len() > 512 {
                marks.row_top.clear();
                marks.label_mid.clear();
            }
            marks.top_row = top_row;
        }
        let view: Entity<Self> = cx.entity();
        let timeline = list(self.list.clone(), move |ix, window, cx| {
            view.update(cx, |this, cx| this.render_row(ix, window, cx))
        })
        .size_full();

        let following = self.list.is_following_tail();
        let jump = (!following && !self.messages.is_empty()).then(|| {
            let label = if self.new_below > 0 {
                fill(t::JUMP_NEW, &[("n", &self.new_below.to_string())])
            } else {
                t::JUMP_LATEST.to_string()
            };
            // Its own strip under the list, so it never covers a row.
            div()
                .flex_none()
                .pt(space::S8)
                .pb(space::S4)
                .flex()
                .justify_center()
                .child(
                    jump_pill("jump-latest", label, Sym::ArrowDown, cx).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.jump_to_latest();
                            cx.notify();
                        },
                    )),
                )
        });
        let search_bar = self.render_search_bar(cx);
        let came_from = self.render_came_from(cx);
        let find_bar = self.render_find_bar(cx);
        let jump_unread = self.first_unread_above().then(|| {
            div()
                .absolute()
                .top(space::S12)
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    jump_pill(
                        "jump-unread",
                        fill(t::JUMP_UNREAD, &[("n", &self.unread_at_open.to_string())]),
                        Sym::ArrowUp,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.jump_to_first_unread();
                        cx.notify();
                    })),
                )
        });
        // One pill at the top at a time: the unread jump wins.
        let jump_unread = jump_unread.map(IntoElement::into_any_element).or(came_from);
        // §2.14: older messages loading show 2 message skeleton rows in the
        // flow above the first message: row 0 draws them, so they scroll
        // with the messages and never clip the first one (`row.rs`).
        // §2.17, R2-01: a 话题 with no messages still opens with its start
        // block and a compact "no messages" line, never a blank column.
        let empty = (self.v2 && self.messages.is_empty() && !self.has_older)
            .then(|| self.render_empty_thread(&topic, cx));
        // §2.17, T-01: once the day label of the first row on screen has
        // gone under the header line, that day floats as a pill (h24, float
        // surface) 2 under it. It is the label's own place, so the same date
        // never shows twice, and nothing behind the pill but the label hides.
        let sticky_ix = (self.v2 && jump_unread.is_none())
            .then(|| self.list.logical_scroll_top())
            .filter(|top| self.date_label_gone(top.item_ix, top.offset_in_item))
            .and_then(|top| {
                let m = self.messages.get(top.item_ix)?;
                let label = self
                    .row_meta
                    .get(top.item_ix)
                    .map(|meta| meta.date_label.clone())
                    .unwrap_or_else(|| v2::date_label(m.created_at).into());
                Some((model::key(m).to_string(), label))
            });
        self.sticky_row = sticky_ix.as_ref().map(|(k, _)| k.clone());
        // A native page that fills the row under the pill's place would be
        // cut across its whole width below the pill (a blank strip in the
        // card): while one shows there the pill is not drawn, and the page
        // is cut at the header line like every other row.
        let page_under = crate::ui::web_embed::page_under_band(window, cx);
        let sticky_date = sticky_ix.map(|(_, label)| {
            use crate::ui::native::{NativeType as _, native_colors};
            let n = native_colors(cx);
            div()
                .absolute()
                .top(STICKY_TOP)
                .left_0()
                .right_0()
                .h(STICKY_H)
                .pl(v2::LEADING)
                .pr(v2::SIDE)
                .flex()
                .justify_center()
                // P-02: a native page under the pill is cut below it, so
                // the pill stays on top (`web_embed::clip_band`).
                .child(crate::ui::web_embed::clip_band(!page_under))
                .children((!page_under).then(|| {
                    ui::float_surface(cx)
                        .h(STICKY_H)
                        .px(space::S12)
                        .rounded_full()
                        .flex()
                        .items_center()
                        .n_section()
                        .n_figures()
                        .text_color(n.secondary)
                        .child(label)
                }))
        });
        // §2.2: content scrolls under the header band with no fade. When
        // there is more below (the jump pill shows), the list's bottom edge
        // fades over 24 so its last row is never a hard mid-glyph cut.
        let bottom_edge = (!following && !self.messages.is_empty()).then(|| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(space::S24)
                .bg(gpui::linear_gradient(
                    0.,
                    gpui::linear_color_stop(colors.content, 0.),
                    gpui::linear_color_stop(colors.content.opacity(0.), 1.),
                ))
        });

        div()
            .id("timeline")
            .track_focus(&self.key_focus)
            .key_context(KEY_CONTEXT)
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                this.note_pointer_move(event.position, cx);
            }))
            .on_action(
                cx.listener(|this, _: &crate::views::rail::SelectPrevious, _, cx| {
                    this.move_keyboard_row(-1, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::views::rail::SelectNext, _, cx| {
                    this.move_keyboard_row(1, cx)
                }),
            )
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.key == "r"
                    && !k.modifiers.modified()
                    && this.key_focus.is_focused(window)
                    && this.reply_to_keyboard_row(cx)
                {
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(colors.content)
            .children(
                self.show_header
                    .then(|| self.render_header(&topic, window, cx)),
            )
            .children(search_bar)
            .children(find_bar)
            .child(match empty {
                Some(empty) => div().flex_1().min_h(px(0.)).child(empty),
                None => div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .child(timeline)
                    .children(bottom_edge)
                    .children(sticky_date)
                    .children(jump_unread),
            })
            .children(jump)
            // The 话题 page shows a member at work as the plan card at the
            // foot of the list (`timeline/plan.rs`), not the pending row.
            .children((!self.v2).then(|| self.render_live(window, cx)).flatten())
            .children(
                self.render_typing(cx)
                    .map(|el| self.v2_column(el.into_any_element())),
            )
            .children(self.probe_element())
            .into_any_element()
    }
}

/// The sticky date pill: h24, 2 under the header line (§2.17).
const STICKY_TOP: Pixels = space::S2;
const STICKY_H: Pixels = space::S24;

impl TimelineView {
    /// The thread's key focus (a region of the window, F6).
    pub fn focus_handle(&self) -> gpui::FocusHandle {
        self.key_focus.clone()
    }

    /// The first row on screen starts `offset` into row `ix`: its day label
    /// is gone under the pill's place (or the row has none, so the label of
    /// its day is above it).
    fn date_label_gone(&self, ix: usize, offset: Pixels) -> bool {
        let Some(message) = self.messages.get(ix) else {
            return false;
        };
        let start = ix == 0 && !self.has_older;
        let cur_day = self
            .row_meta
            .get(ix)
            .map(|m| m.day)
            .unwrap_or_else(|| model::local_day(message.created_at));
        let own_label = start
            || match ix.checked_sub(1) {
                None => true,
                Some(pi) => {
                    let prev_day = self.row_meta.get(pi).map(|m| m.day).unwrap_or_else(|| {
                        self.messages
                            .get(pi)
                            .and_then(|p| model::local_day(p.created_at))
                    });
                    prev_day != cur_day
                }
            };
        if !own_label {
            return true;
        }
        let key = model::key(message);
        // Not painted yet: a plain day row has its label 24 + 8 down; the
        // start block's height is not known, so the pill waits a frame.
        let mid = self
            .date_marks
            .borrow()
            .label_mid
            .get(key)
            .copied()
            .or((!start).then_some(space::S32));
        // The label's middle has passed the pill's middle: the pill covers
        // the rest of it, in its place.
        mid.is_some_and(|mid| mid - offset < STICKY_TOP + STICKY_H / 2.)
    }

    /// Marks where row `key` and its own date label are painted.
    pub(super) fn date_mark(&self, key: &str, label: bool) -> impl IntoElement {
        let marks = self.date_marks.clone();
        let key = key.to_string();
        gpui::canvas(
            move |bounds, window, _| {
                let mut marks = marks.borrow_mut();
                if !label {
                    marks.row_top.insert(key, bounds.top());
                    return;
                }
                let Some(top) = marks.row_top.get(&key).copied() else {
                    return;
                };
                // Only refresh the window when the top visible row's own date
                // label differs from what `date_label_gone` assumed this frame.
                let mid = bounds.center().y - top;
                let is_top = marks
                    .top_row
                    .as_ref()
                    .filter(|(k, _)| k == &key)
                    .map(|(_, is_start)| *is_start);
                let old = marks.label_mid.insert(key, mid);
                if let Some(is_start) = is_top {
                    let prev = old.or((!is_start).then_some(space::S32));
                    if prev.is_none_or(|p| (p - mid).abs() > px(0.5)) {
                        window.refresh();
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The search bar of a 话题 opened at a search hit (COMPLETENESS §2.17):
    /// 40 pt under the toolbar, the query, `2 / 7`, the previous and next
    /// hit, and close (back to the newest message).
    fn render_search_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::{
            copy::search as sc,
            ui::native::{NativeType as _, native_colors},
        };
        let search = self.focus.search.as_ref()?;
        let n = native_colors(cx);
        let total = search.hits.len();
        let button = |id: &'static str, sym: Sym, name: &'static str, enabled: bool| {
            ui::native::disabled_push(
                ui::native::icon_button_sym(id, sym, name, ui::native::IconSize::Small, cx),
                !enabled,
                cx,
            )
        };
        let leading = if self.v2 {
            v2::LEADING
        } else {
            theme::CONTENT_GUTTER
        };
        Some(
            div()
                .flex_none()
                .h(crate::ui::native::tokens::height::FOOTER_ROW)
                .pl(leading)
                .pr(v2::SIDE)
                .border_b_1()
                .border_color(n.separator)
                .flex()
                .items_center()
                .gap(space::S8)
                .child(ui::sym(Sym::Search, ui::SymSize::INLINE, n.secondary))
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(240.))
                        .h(theme::size::CHIP)
                        .px(space::S8)
                        .rounded(theme::radius::SM)
                        .bg(n.fill)
                        .flex()
                        .items_center()
                        .n_body()
                        .text_color(n.label)
                        .child(div().min_w_0().one_line().child(search.query.clone())),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex_none()
                        .t_meta()
                        .tnum()
                        .text_color(n.secondary)
                        .child(fill(
                            sc::BAR_POSITION,
                            &[
                                ("n", &(search.index + 1).to_string()),
                                ("total", &total.to_string()),
                            ],
                        )),
                )
                .child(
                    button(
                        "search-older",
                        Sym::ChevronUp,
                        sc::BAR_OLDER,
                        search.index + 1 < total,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.step_search(true, cx))),
                )
                .child(
                    button(
                        "search-newer",
                        Sym::ChevronDown,
                        sc::BAR_NEWER,
                        search.index > 0,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.step_search(false, cx))),
                )
                .child(
                    button("search-close", Sym::Close, sc::BAR_CLOSE, true)
                        .on_click(cx.listener(|this, _, _, cx| this.close_search(cx))),
                )
                .into_any_element(),
        )
    }
}

/// A 28 pt level-1 pill: the jump to the first unread or to the latest.
fn jump_pill(id: &'static str, label: String, glyph: Sym, cx: &App) -> gpui::Stateful<gpui::Div> {
    let colors = theme::colors(cx);
    pill_base(id, cx)
        .pl(space::S12)
        .pr(space::S10)
        .child(label)
        .child(ui::icon(glyph, theme::icon::CHIP, colors.text_2))
}

/// The same pill with its glyph leading: 返回 to the place a jump came
/// from (`timeline/resume.rs`).
fn back_pill(id: &'static str, label: String, cx: &App) -> gpui::Stateful<gpui::Div> {
    let colors = theme::colors(cx);
    pill_base(id, cx)
        .pl(space::S10)
        .pr(space::S12)
        .child(ui::icon(Sym::ChevronLeft, theme::icon::CHIP, colors.text_2))
        .child(label)
}

fn pill_base(id: &'static str, cx: &App) -> gpui::Stateful<gpui::Div> {
    let colors = theme::colors(cx);
    ui::float_surface(cx)
        .id(id)
        .h(px(28.))
        .rounded_full()
        .gap(space::S6)
        .t_ui()
        .medium()
        .tnum()
        .text_color(colors.text_1)
        .hover(|el| el.bg(colors.raised))
        .active(|el| el.bg(colors.pressed))
}

#[cfg(test)]
mod keyboard_tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        data::ChatProvider,
        fake::v2::{DEV, T_RECONNECT, V2Samples},
    };

    /// 引用了 n 处 starts folded; opening it makes the row taller by its lines,
    /// and folding it gives the height back.
    #[gpui::test]
    fn the_sent_references_open_and_fold_in_the_row(cx: &mut gpui::TestAppContext) {
        use crate::fake::v2::{GROWTH, T_REPORT, refs_samples::THREE_MESSAGE};
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::with_refs();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(GROWTH.into(), T_REPORT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let mut grow = 0.;
        let mut height = |view: &Entity<TimelineView>, cx: &mut gpui::VisualTestContext| {
            // A taller window draws a frame without measuring the rows again.
            grow += 1.;
            cx.simulate_resize(gpui::size(px(900.), px(1600.) + px(grow)));
            cx.run_until_parked();
            view.update(cx, |this, _| {
                let ix = this.row_index(THREE_MESSAGE).expect("the row is listed");
                let row = this.list.bounds_for_item(ix).expect("the row is drawn");
                row.size.height
            })
        };
        let folded = height(&view, cx);
        let toggle = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                crate::views::refs::hub(cx)
                    .update(cx, |h, cx| h.toggle_sent_refs(THREE_MESSAGE.into(), cx))
            })
        };
        toggle(cx);
        let open = height(&view, cx);
        assert!(open > folded, "the lines show under the row: {open:?}");
        toggle(cx);
        assert_eq!(height(&view, cx), folded);
    }

    /// R2-12: with the thread focused, ↑ picks the newest message (its
    /// toolbar shows, as under the pointer) and walks back; ↓ comes forward.
    #[gpui::test]
    fn arrow_keys_move_the_keyboard_row(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let keys = |view: &Entity<TimelineView>, cx: &mut gpui::VisualTestContext| {
            view.update(cx, |this, _| {
                let all: Vec<String> = this
                    .messages
                    .iter()
                    .map(|m| model::key(m).to_string())
                    .collect();
                (all, this.hovered.clone())
            })
        };
        let (all, none) = keys(&view, cx);
        assert!(all.len() >= 2, "the sample 话题 has messages");
        assert!(none.is_none());
        view.update_in(cx, |this, window, cx| window.focus(&this.key_focus, cx));
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(
            keys(&view, cx).1.as_ref(),
            all.last(),
            "↑ starts at the newest"
        );
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        assert_eq!(
            keys(&view, cx).1.as_ref(),
            all.get(all.len() - 2),
            "↑ walks back"
        );
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        assert_eq!(keys(&view, cx).1.as_ref(), all.last(), "↓ comes forward");
    }

    /// R on the keyboard row emits a quote of it; R without a keyboard row
    /// does nothing.
    #[gpui::test]
    fn r_replies_to_the_keyboard_row(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, e: &TimelineEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        view.update_in(cx, |this, window, cx| window.focus(&this.key_focus, cx));
        cx.simulate_keystrokes("r");
        cx.run_until_parked();
        assert!(events.borrow().is_empty(), "no row picked yet");
        cx.simulate_keystrokes("up r");
        cx.run_until_parked();
        let newest = view.update(cx, |this, _| this.messages.last().cloned().unwrap());
        assert_eq!(
            events.borrow().as_slice(),
            &[TimelineEvent::Quote {
                group_id: newest.group_id.clone(),
                topic_id: newest.topic_id.clone(),
                message_id: newest.id.clone(),
                author_id: Some(newest.author_id.clone()),
            }]
        );
    }

    /// A click on an avatar @s the sender once and quotes nothing.
    #[gpui::test]
    fn avatar_click_mentions_once_without_a_quote(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, e: &TimelineEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let theirs = view.update(cx, |this, cx| {
            let m = this
                .messages
                .iter()
                .find(|m| this.me.as_deref() != Some(m.author_id.as_str()))
                .cloned()
                .expect("a message from someone else");
            this.mention(&m.author_id, cx);
            m
        });
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            &[TimelineEvent::Mention {
                member_id: theirs.author_id.clone(),
            }]
        );
    }

    /// 撤回: my own messages within 24 hours; never someone else's.
    #[gpui::test]
    fn recall_is_mine_within_a_day(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        view.update(cx, |this, _| {
            let me = this.me.clone().expect("signed in");
            let mut m = this.messages.last().cloned().expect("a message");
            let now = crate::selftest::clock::now_ms();
            m.author_id = me;
            m.deleted_at = None;
            m.created_at = now - 60_000;
            assert!(this.can_recall(&m), "mine, a minute old");
            m.created_at = now - 25 * 60 * 60 * 1000;
            assert!(!this.can_recall(&m), "mine, over a day old");
            m.created_at = now - 60_000;
            m.author_id = "someone-else".into();
            assert!(!this.can_recall(&m), "someone else's");
        });
    }

    /// 撤回 keeps my text for 重新编辑, which hands it to the composer.
    #[gpui::test]
    fn recall_then_reedit_returns_the_text(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, e: &TimelineEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let mine = view.update(cx, |this, _| {
            let me = this.me.clone().expect("signed in");
            this.messages
                .iter()
                .rev()
                .find(|m| m.author_id == me && m.deleted_at.is_none() && !m.id.is_empty())
                .cloned()
        });
        let Some(mut mine) = mine else {
            panic!("the sample 话题 has a message of mine");
        };
        // The sample may be old; recall works on a fresh one.
        mine.created_at = crate::selftest::clock::now_ms();
        view.update(cx, |this, cx| {
            assert!(!this.can_reedit(&mine));
            this.recall(&mine, cx);
        });
        cx.run_until_parked();
        let mut gone = mine.clone();
        gone.deleted_at = Some(1);
        view.update(cx, |this, cx| {
            assert!(this.can_reedit(&gone));
            this.reedit(&gone, cx);
        });
        assert_eq!(
            events.borrow().as_slice(),
            &[TimelineEvent::Reedit {
                group_id: mine.group_id.clone(),
                topic_id: mine.topic_id.clone(),
                body: mine.body.clone(),
                mentions: mine.mentions.clone(),
            }]
        );
    }

    /// The hover toolbar's 更多 menu stays open while the pointer travels
    /// from ⋯ down into the menu, off the message row (the row used to drop
    /// its toolbar on leave, and the menu anchored to it with it).
    #[gpui::test]
    fn the_more_menu_stays_when_the_pointer_leaves_the_row(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, point, px};
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let chat = crate::data::main_topic_id(DEV);
        provider.send(crate::data::SendRequest {
            group_id: DEV.into(),
            topic_id: chat,
            body: "111".into(),
            mentions: Vec::new(),
            quote_of: None,
        });
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services
                .nav
                .update(cx, |nav, cx| nav.open_group_chat(DEV.into(), cx));
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();
        let key = view.read_with(cx, |this, _| {
            model::key(this.messages.last().expect("the message")).to_string()
        });
        let row = cx.debug_bounds("message-row").expect("the row is drawn");
        cx.simulate_mouse_move(row.center(), None, Modifiers::none());
        cx.run_until_parked();
        let more = cx
            .debug_bounds("hover-toolbar-more")
            .expect("the toolbar shows under the pointer");
        cx.simulate_click(more.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |this, _| this.menu_open.clone()),
            Some(key.clone()),
            "⋯ opened the menu"
        );
        // Down toward the menu, below the row.
        let below = point(more.center().x, row.bottom() + px(40.));
        cx.simulate_mouse_move(below, None, Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("hover-toolbar-more").is_some(),
            "the toolbar (and its menu) stays"
        );
        assert_eq!(
            view.read_with(cx, |this, _| this.menu_open.clone()),
            Some(key),
            "the menu is still open"
        );
    }

    /// A done card (已交付) answers like a message row: its avatar @s the
    /// member, the hover toolbar's 回复 and a double-click on the card quote
    /// it (the special row used to skip the row's handlers).
    #[gpui::test]
    fn a_done_card_mentions_and_quotes_like_a_message(cx: &mut gpui::TestAppContext) {
        use crate::fake::v2::FORGE;
        use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services.nav.update(cx, |nav, cx| {
                nav.open_topic(DEV.into(), T_RECONNECT.into(), cx)
            });
            TimelineView::new(services, cx)
        });
        view.update(cx, |this, cx| this.set_v2(true, cx));
        cx.run_until_parked();
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, e: &TimelineEvent, _| {
                sink.borrow_mut().push(e.clone())
            })
            .detach()
        });
        let done = view.read_with(cx, |this, _| {
            this.messages
                .iter()
                .find(|m| matches!(this.v2_special(m), Some(v2::Special::Done { .. })))
                .cloned()
                .expect("the sample 话题 has a done card")
        });
        assert_eq!(done.author_id, FORGE);
        let key = model::key(&done).to_string();
        // `debug_bounds` takes a static selector; a test can leak two.
        let selector = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let quote = TimelineEvent::Quote {
            group_id: done.group_id.clone(),
            topic_id: done.topic_id.clone(),
            message_id: done.id.clone(),
            author_id: Some(FORGE.into()),
        };
        let mention = TimelineEvent::Mention {
            member_id: FORGE.into(),
        };

        // A click on the card's avatar @s Forge.
        let avatar = cx
            .debug_bounds(selector(format!("avatar-{key}")))
            .expect("the done card's avatar is drawn");
        cx.simulate_click(avatar.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(events.borrow().as_slice(), std::slice::from_ref(&mention));

        // The hover toolbar shows on the card; its 回复 quotes it.
        let card = cx
            .debug_bounds(selector(format!("special-{key}")))
            .expect("the done card is drawn");
        cx.simulate_mouse_move(card.center(), None, Modifiers::none());
        cx.run_until_parked();
        let reply = cx
            .debug_bounds("hover-toolbar-reply")
            .expect("the toolbar shows on the done card");
        cx.simulate_click(reply.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            &[mention.clone(), quote.clone()]
        );

        // A double-click on the card's text quotes it too.
        let at = card.center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                position: at,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
                click_count,
            });
        }
        cx.run_until_parked();
        assert_eq!(events.borrow().as_slice(), &[mention, quote.clone(), quote]);
    }

    #[gpui::test]
    fn wheel_scroll_suppresses_hover_churn_until_settled_or_mouse_moved(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, TouchPhase, point, px};
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let provider: Arc<dyn ChatProvider> = V2Samples::new();
        let chat = crate::data::main_topic_id(DEV);
        for i in 0..45 {
            provider.send(crate::data::SendRequest {
                group_id: DEV.into(),
                topic_id: chat.clone(),
                body: format!("scroll-hover row {i}"),
                mentions: Vec::new(),
                quote_of: None,
            });
        }
        let (view, cx) = cx.add_window_view(move |_, cx| {
            let services = Services::new(provider, cx);
            services
                .nav
                .update(cx, |nav, cx| nav.open_group_chat(DEV.into(), cx));
            TimelineView::new(services, cx)
        });
        cx.run_until_parked();

        // 1. Idle pointer move activates hover immediately (aim into the middle of the list
        // viewport so the bottom `jump-latest` strip appearing on scroll never covers `cursor`).
        let row = cx.debug_bounds("message-row").expect("visible message row");
        let cursor = point(row.left() + px(80.), (row.top() - px(120.)).max(px(120.)));
        cx.simulate_mouse_move(cursor, None, Modifiers::none());
        cx.run_until_parked();
        let initial_hover = view.read_with(cx, |this, _| this.hovered.clone());
        assert!(
            initial_hover.is_some(),
            "hover activates immediately when idle"
        );

        // 2. Wheel scroll clears active hover once and suppresses hover churn across wheel ticks.
        for _ in 0..4 {
            cx.simulate_event(ScrollEvent {
                position: cursor,
                delta: ScrollDelta::Pixels(point(px(0.), px(48.))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
        }
        assert_eq!(
            view.read_with(cx, |this, _| this.hovered.clone()),
            None,
            "active hover clears during wheel scrolling so passing rows do not rebuild toolbars"
        );
        assert!(
            view.read_with(cx, |this, app| this.is_scrolling(app)),
            "scroll quiet window is active"
        );

        // 3. Advancing past the 120 ms quiet window settles hover onto the row under cursor.
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        assert!(
            view.read_with(cx, |this, app| !this.is_scrolling(app)),
            "scroll quiet window expired"
        );
        assert!(
            view.read_with(cx, |this, _| this.hovered.is_some()),
            "hover settles onto the stationary row once scrolling stops"
        );

        // 4. Deliberate mouse movement mid-scroll exits the quiet window immediately.
        cx.simulate_event(ScrollEvent {
            position: cursor,
            delta: ScrollDelta::Pixels(point(px(0.), px(-48.))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
        assert!(view.read_with(cx, |this, _| this.hovered.is_none()));
        cx.simulate_mouse_move(point(cursor.x + px(8.), cursor.y), None, Modifiers::none());
        cx.run_until_parked();
        assert!(
            view.read_with(cx, |this, app| !this.is_scrolling(app)
                && this.hovered.is_some()),
            "deliberate pointer move restores hover immediately without waiting for timer"
        );

        // 5. If a fast fling jumps `visible_range` past the previously hovered row without a
        // new message row firing `on_hover(true)` (e.g. cursor lands on a divider/gap),
        // `hovered` must settle to `None` instead of ghost-hovering an off-screen row.
        view.update(cx, |this, cx| {
            this.hovered = Some("offscreen-ghost".into());
            this.pending_hover = Some("offscreen-ghost".into());
            this.visible_range.set((0, 5));
            this.note_user_scroll((0, 5), cx);
        });
        cx.executor().advance_clock(Duration::from_millis(150));
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |this, _| this.hovered.clone()),
            None,
            "off-screen pending_hover is evicted instead of ghost-hovering after scroll settles"
        );
    }
}
