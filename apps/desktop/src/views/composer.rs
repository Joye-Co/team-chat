//! The composer: a multi-line field that grows to 8 lines. Chinese IME works
//! through the platform input handler of gpui-component's input (marked text
//! is underlined, the candidate window follows the cursor).
//!
//! Keys: Enter and Cmd+Enter send, Shift+Enter adds a line. Enter during IME
//! composition confirms the candidate and does not send. `@` opens the member
//! list (Up, Down, Enter or Tab pick, Esc closes). Up in an empty composer
//! edits my last message; Esc cancels the edit or removes the quote.
//!
//! Without an open topic it starts a new topic in the current 群; the first
//! line becomes the title. Each topic (and each 群's new topic) keeps its own
//! draft in the provider: text, mentions, quote and pending files. Pasted or
//! dropped files and images become chips until the message is sent.

pub(crate) mod model;
mod native;
mod relay;
#[cfg(test)]
mod tests;

use std::time::Instant;

use gpui::{
    AppContext, ClipboardEntry, Context, ElementId, Entity, EntityInputHandler, ExternalPaths,
    Focusable as _, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use gpui_component::{
    Disableable as _, Selectable as _, Sizable as _,
    input::{
        Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Paste, Textarea, TextareaState,
    },
};

use crate::ui::NamedButton as _;
use crate::ui::native::NativeType as _;
use crate::ui::native::tokens::metrics;
use crate::{
    app::{Changes, Services},
    copy::{composer as c, fill},
    data::{
        Change, DraftKey, DraftRef, Member, MemberId, MessageId, NewFile, PendingFile, SendRequest,
        StartTopicRequest,
    },
    theme::{self, Type as _, space},
    ui::{self, Sym},
};

pub use model::MentionQuery;

/// Longest body the protocol accepts.
pub const MAX_BODY_CHARS: usize = 32_768;
/// Messages searched for the one Up edits and for the quoted message.
const RECENT_MESSAGES: usize = 200;
/// Display width units (CJK 2, Latin 1) of the title in `回复「title」`.
/// With the fixed 8 units it fits a 14 pt line in the narrowest field.
pub(crate) const PLACEHOLDER_TITLE_UNITS: usize = 44;
/// Display width units of the group name in the new-topic placeholder; with
/// the fixed 30 units it fits the same line.
pub(crate) const PLACEHOLDER_GROUP_UNITS: usize = 24;

/// `回复「title」` with the title cut to fit; an empty title is `（无标题）`.
pub(crate) fn reply_placeholder(title: &str) -> String {
    let title = crate::views::sidebar::topic_display_title(title).0;
    fill(
        c::PLACEHOLDER_REPLY,
        &[(
            "title",
            &crate::ui::emoji::clip_units(&title, PLACEHOLDER_TITLE_UNITS),
        )],
    )
}

/// `在「群」发起新话题，第一行是标题` with the group name cut to fit.
pub(crate) fn new_topic_placeholder(group: &str) -> String {
    let group = crate::views::sidebar::topic_line(group);
    fill(
        c::PLACEHOLDER_NEW_IN,
        &[(
            "group",
            &crate::ui::emoji::clip_units(&group, PLACEHOLDER_GROUP_UNITS),
        )],
    )
}

/// The v2 群 page composer: `在开发里开个话题，或 @ 成员交代…`, the 群
/// name cut like the new-topic placeholder's.
pub(crate) fn group_page_placeholder(group: &str) -> String {
    let group = crate::views::sidebar::topic_line(group);
    fill(
        crate::copy::group_page::GROUP_PAGE_COMPOSER,
        &[(
            "group",
            &crate::ui::emoji::clip_units(&group, PLACEHOLDER_GROUP_UNITS),
        )],
    )
}

/// The message being edited.
#[derive(Clone, Debug, PartialEq, Eq)]
struct EditTarget {
    group_id: String,
    message_id: MessageId,
}

/// The quote chip.
#[derive(Clone, Debug)]
struct QuoteChip {
    message_id: MessageId,
    text: String,
}

/// The open @ list.
#[derive(Clone, Debug)]
struct MentionPopup {
    query: MentionQuery,
    results: Vec<Member>,
    selected: usize,
}

pub struct ComposerView {
    services: Services,
    input: Entity<TextareaState>,
    /// Whose draft the composer shows. `None` when no 群 is open.
    key: Option<DraftKey>,
    /// The text the composer last saw or set, to tell user edits from ours.
    last_text: String,
    /// Counts the 截图 clicks on Windows: only the latest one waits for its picture.
    #[cfg(target_os = "windows")]
    snip: u64,
    /// Members picked from the @ list for the current draft.
    picked: Vec<MemberId>,
    quote: Option<QuoteChip>,
    files: Vec<PendingFile>,
    /// inc-refs: the reference chips of the draft (引用提问, REFS §A4).
    refs: Vec<DraftRef>,
    /// A second ⌘A selected the chips (quote, references, files) with the text:
    /// Backspace or Delete then removes them too. Typing, a click or a new
    /// selection drops it.
    chips_selected: bool,
    /// The width of the chip row as last painted, in points (0 before the first paint):
    /// the reference chips fold into "+N" by the rows they really take.
    chips_room: std::rc::Rc<std::cell::Cell<f32>>,
    mention: Option<MentionPopup>,
    editing: Option<EditTarget>,
    typing: model::TypingThrottle,
    too_long: bool,
    /// Files the last paste or drop could not add (folders, over 2 GB).
    rejected: Vec<String>,
    /// The emoji picker is open.
    emoji_open: bool,
    /// Where the press that closed the emoji picker from outside went down.
    emoji_closed_at: Option<gpui::Point<gpui::Pixels>>,
    /// The format bar is shown (the `Aa` toggle).
    format_open: bool,
    /// Bounds of the composer box in the window, for the @ list's anchor.
    anchor: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    /// The v2 style of the 话题 page: its placeholder, two tools and the
    /// 单独问 hint (topic track).
    v2: bool,
    /// The placeholder must be set again on the next render.
    placeholder_stale: bool,
    /// The member at work in the open 话题 (v2): the field says 插一句…
    /// and that the member reads it before its next step.
    working: Option<String>,
    /// Bumped on every hub notification so `working` and `relay_line` only
    /// query the provider when inputs or data actually change.
    hub_gen: u64,
    working_key: Option<(bool, bool, Option<DraftKey>, u64)>,
    relay_cache: Option<(RelayCacheKey, Option<relay::RelayLine>)>,
    _subscriptions: Vec<Subscription>,
}

type RelayCacheKey = (bool, Option<DraftKey>, String, Vec<MemberId>, u64);

impl ComposerView {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                // One line empty; the box grows with the text to about 40 %
                // of the topic view in the smallest window (§7.4), then
                // scrolls inside.
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(c::PLACEHOLDER)
        });
        let refs_hub = crate::views::refs::hub(cx);
        let subscriptions = vec![
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::Change = event {
                    this.on_text_changed(window, cx);
                }
            }),
            cx.observe_in(&services.nav, window, |this, _, window, cx| {
                this.sync_key(window, cx);
            }),
            cx.subscribe(&services.hub, |this, _, changes: &Changes, cx| {
                this.on_changes(changes, cx);
            }),
            // --- inc-refs: a chip was added to a draft; this composer had focus.
            cx.subscribe_in(
                &refs_hub,
                window,
                |this, _, event: &crate::views::refs::RefsEvent, window, cx| {
                    this.on_refs_event(event, window, cx);
                },
            ),
            cx.on_focus_in(&input.focus_handle(cx), window, move |_, _, cx| {
                crate::views::refs::note_focus(false, cx);
                // The 单独问 hint shows only while the composer has focus.
                cx.notify();
            }),
            // --- end inc-refs
            cx.on_focus_out(&input.focus_handle(cx), window, move |_, _, _, cx| {
                cx.notify()
            }),
        ];
        let mut this = Self {
            services,
            input,
            key: None,
            last_text: String::new(),
            #[cfg(target_os = "windows")]
            snip: 0,
            picked: Vec::new(),
            quote: None,
            files: Vec::new(),
            refs: Vec::new(),
            chips_selected: false,
            chips_room: Default::default(),
            mention: None,
            editing: None,
            typing: model::TypingThrottle::default(),
            too_long: false,
            rejected: Vec::new(),
            emoji_open: false,
            emoji_closed_at: None,
            format_open: false,
            anchor: Default::default(),
            v2: false,
            placeholder_stale: false,
            working: None,
            hub_gen: 0,
            working_key: None,
            relay_cache: None,
            _subscriptions: subscriptions,
        };
        this.sync_key(window, cx);
        this
    }

    /// Who reads the draft before their next step in the open 话题 (v2 only):
    /// the members at work it @s, or with no @ the one a plain message goes to.
    /// A draft that @s only others reaches no one at work.
    fn working_member(&self) -> Option<String> {
        if !self.v2 || self.editing.is_some() {
            return None;
        }
        let key = self.key.as_ref()?;
        let topic = key.topic_id.as_deref()?;
        let runs = self.services.provider.runs(&key.group_id, topic);
        let owner = self
            .services
            .provider
            .topic(&key.group_id, topic)
            .and_then(|t| t.owner_id);
        let lead = crate::views::topic_page::lead_run(&runs, owner.as_deref())?;
        // Only a member at work has a next step to read a message before: a run that
        // waits, is held or is over gets the plain composer. 停止 was pressed: the
        // member stops at this step, so no next step reads a message either.
        let reads = |run: &&crate::data::BotRunSummary| {
            crate::data::run_phase::phase_of(run).0 == crate::data::run_phase::RunPhase::Working
                && !self.services.provider.run_stopping(&run.id)
        };
        let name = |run: &crate::data::BotRunSummary| {
            crate::views::shell::member_name(&self.services, &run.bot_id)
        };
        // The same reading of the draft as sending it.
        let mentioned = model::resolve_mentions(
            &self.last_text,
            &self.picked,
            &self.services.provider.members(),
            &self.group_member_ids(),
        );
        if mentioned.is_empty() {
            return Some(lead).filter(reads).map(name).filter(|n| !n.is_empty());
        }
        let at_work = crate::views::topic_page::working_runs(&runs);
        let names: Vec<String> = mentioned
            .iter()
            .filter_map(|id| at_work.iter().copied().find(|r| r.bot_id == *id))
            .filter(reads)
            .map(name)
            .filter(|n| !n.is_empty())
            .collect();
        (!names.is_empty()).then(|| names.join("、"))
    }

    /// Switches to the v2 style of the 话题 page (topic track).
    pub fn set_v2(&mut self, v2: bool, cx: &mut Context<Self>) {
        if self.v2 != v2 {
            self.v2 = v2;
            self.placeholder_stale = true;
            cx.notify();
        }
    }

    /// Focuses the field with the caret at the end and opens the @ list for
    /// a draft that ends in `@query` (screenshot scenes).
    pub fn preview_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let len = text.len();
        self.input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(len..len, cx);
        });
        self.update_mention(&text, cx);
        cx.notify();
    }

    /// Opens the format bar and the emoji picker (screenshot scenes).
    pub fn preview_tools(&mut self, cx: &mut Context<Self>) {
        self.format_open = true;
        self.emoji_open = true;
        cx.notify();
    }

    /// The draft key the navigation points at.
    fn nav_key(&self, cx: &Context<Self>) -> Option<DraftKey> {
        let nav = self.services.nav.read(cx);
        match (&nav.topic, nav.current_group()) {
            (Some((g, t)), _) => Some(DraftKey::topic(g.clone(), t.clone())),
            (None, Some(g)) => Some(DraftKey::new_topic(g)),
            (None, None) => None,
        }
    }

    fn text(&self, cx: &Context<Self>) -> String {
        self.input.read(cx).value().to_string()
    }

    fn composing(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.input.update(cx, |state, cx| {
            state.marked_text_range(window, cx).is_some()
        })
    }

    /// Replaces the field's text (no change event) and puts the cursor at the end.
    fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.last_text = text.to_string();
        let len = text.len();
        self.input.update(cx, |state, cx| {
            state.set_value(text.to_string(), window, cx);
            state.set_selected_range(len..len, cx);
        });
    }

    /// Saves the old draft and loads the new one when the open topic or 群 changes.
    fn sync_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.nav_key(cx);
        if key == self.key {
            return;
        }
        if self.editing.take().is_none() {
            self.save_text(cx);
        }
        self.key = key;
        self.mention = None;
        self.too_long = false;
        self.rejected.clear();
        let draft = self
            .key
            .as_ref()
            .map(|k| self.services.provider.draft(k))
            .unwrap_or_default();
        self.picked = draft.mentions;
        self.set_text(&draft.body, window, cx);
        self.refresh_extras(cx);
        self.update_placeholder(window, cx);
        self.take_refs_focus(window, cx);
        cx.notify();
    }

    // --- inc-refs: 引用提问 chips (REFS §A4) ---

    /// A chip was added to a draft: reload this draft's text when it is the one (`@name ` may
    /// lead it now) and take the focus.
    fn on_refs_event(
        &mut self,
        event: &crate::views::refs::RefsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let crate::views::refs::RefsEvent::Added(key) = event else {
            return;
        };
        if self.key.as_ref() != Some(key) || self.editing.is_some() {
            return;
        }
        let draft = self.services.provider.draft(key);
        if draft.body != self.text(cx) {
            self.picked = draft.mentions;
            self.set_text(&draft.body, window, cx);
        }
        self.refresh_extras(cx);
        self.take_refs_focus(window, cx);
    }

    /// Focuses the field when 引用提问 asked for this draft's composer.
    fn take_refs_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hub = crate::views::refs::hub(cx);
        if self.key.is_some() && hub.read(cx).focus == self.key {
            hub.update(cx, |h, _| h.focus = None);
            let len = self.text(cx).len();
            self.input.update(cx, |state, cx| {
                state.focus(window, cx);
                state.set_selected_range(len..len, cx);
            });
        }
    }

    fn remove_ref(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(key) = &self.key {
            self.services.provider.remove_draft_ref(key, index);
        }
        if index < self.refs.len() {
            self.refs.remove(index);
        }
        cx.notify();
    }

    /// The chips go with the keyboard alone (the actions run before the
    /// field's own):
    /// - after ⌘A selected the text and the chips, Backspace removes the
    ///   chips with the text;
    /// - Backspace right after an `@name` deletes the whole mention, so a
    ///   quote's @ goes in one press.
    fn on_backspace(
        &mut self,
        _: &gpui_component::input::Backspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.erase_selected_chips(cx) || self.composing(window, cx) {
            return;
        }
        let (selected, cursor) = {
            let state = self.input.read(cx);
            (state.selected_range(), state.cursor())
        };
        if !selected.is_empty() {
            return;
        }
        let text = self.text(cx);
        if let Some(range) = model::mention_before(&text, cursor, &self.mention_names()) {
            cx.stop_propagation();
            self.input.update(cx, |state, cx| {
                state.set_selected_range(range, cx);
                state.replace("", window, cx);
            });
            // `replace` sends no change event.
            self.on_text_changed(window, cx);
        }
    }

    /// Delete after ⌘A: the chips go with the text.
    fn on_delete(
        &mut self,
        _: &gpui_component::input::Delete,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.erase_selected_chips(cx);
    }

    /// Removes the chips ⌘A selected; the field then deletes its selected
    /// text (an empty field has none, so the key stops here). False when no
    /// chip was selected.
    fn erase_selected_chips(&mut self, cx: &mut Context<Self>) -> bool {
        if !std::mem::take(&mut self.chips_selected) {
            return false;
        }
        self.remove_chips(cx);
        if self.text(cx).is_empty() {
            cx.stop_propagation();
        }
        true
    }

    /// Backspace in an empty field (the field passes it on) removes the
    /// newest reference chip, then the quote. A held key stops at the empty
    /// field, so holding it to clear the text keeps the chips.
    fn on_chips_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &event.keystroke;
        if k.key != "backspace"
            || k.modifiers.modified()
            || event.is_held
            || self.editing.is_some()
            || self.composing(window, cx)
            || !self.text(cx).is_empty()
        {
            return;
        }
        if let Some(last) = self.refs.len().checked_sub(1) {
            cx.stop_propagation();
            self.remove_ref(last, cx);
        } else if self.quote.is_some() {
            cx.stop_propagation();
            self.remove_quote(cx);
        }
    }

    /// ⌘A selects the text (the action goes on to the field); a second ⌘A,
    /// with all the text already selected, takes the chips above it too. An
    /// empty field has nothing more to select, so its first ⌘A takes them.
    fn on_select_all(
        &mut self,
        _: &gpui_component::input::SelectAll,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all_text = {
            let state = self.input.read(cx);
            let range = state.selected_range();
            range.start == 0 && range.end == state.value().len()
        };
        self.chips_selected = all_text && self.has_chips();
        cx.notify();
    }

    /// The draft has a chip the field shows (none while editing).
    fn has_chips(&self) -> bool {
        self.editing.is_none()
            && (self.quote.is_some() || !self.refs.is_empty() || !self.files.is_empty())
    }

    /// Removes every chip: the quote, the references and the files.
    fn remove_chips(&mut self, cx: &mut Context<Self>) {
        if self.quote.is_some() {
            self.remove_quote(cx);
        }
        while let Some(last) = self.refs.len().checked_sub(1) {
            self.remove_ref(last, cx);
        }
        for id in self.files.iter().map(|f| f.id.clone()).collect::<Vec<_>>() {
            self.remove_file(&id, cx);
        }
        self.files.clear();
    }

    /// Names a body can @: the 群's active members and the ones picked.
    fn mention_names(&self) -> Vec<String> {
        let group = self.group_member_ids();
        self.services
            .provider
            .members()
            .into_iter()
            .filter(|m| !m.deactivated && (group.contains(&m.id) || self.picked.contains(&m.id)))
            .map(|m| m.name)
            .collect()
    }

    /// The chip selection lasts while the field is focused with all its
    /// text selected.
    fn sync_chip_selection(&mut self, focused: bool, cx: &mut Context<Self>) {
        if !self.chips_selected {
            return;
        }
        let all = {
            let state = self.input.read(cx);
            let range = state.selected_range();
            range.start == 0 && range.end == state.value().len()
        };
        if !focused || !all || !self.has_chips() {
            self.chips_selected = false;
        }
    }

    fn render_refs(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        use crate::views::refs::chips;
        let provider = self.services.provider.clone();
        self.refs
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let open = r.clone();
                let this = cx.entity().downgrade();
                chips::composer_chip(
                    ElementId::Name(format!("ref-chip-{i}").into()),
                    r,
                    chips::updated(r, &provider),
                    chips::flashing(r, cx),
                    self.chips_selected,
                    move |_, cx| chips::open_source(&open, cx),
                    move |_, cx| {
                        let _ = this.update(cx, |this, cx| this.remove_ref(i, cx));
                    },
                    cx,
                )
            })
            .collect()
    }

    // --- end inc-refs ---

    fn update_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = self.placeholder();
        self.input.update(cx, |state, cx| {
            state.set_placeholder(placeholder, window, cx)
        });
    }

    /// The placeholder names the destination (§7.2): `回复「title」`, or
    /// `在「群」发起新话题，第一行是标题`. The placeholder does not cut
    /// itself to the field, so the title and the group name are cut by
    /// display width to fit the narrowest topic view (480 pt, §15): the
    /// fixed text, `」` and `第一行是标题` always stay whole.
    fn placeholder(&self) -> String {
        let provider = &self.services.provider;
        let Some(key) = &self.key else {
            return c::PLACEHOLDER.to_string();
        };
        if self.editing.is_some() {
            return c::PLACEHOLDER_EDIT.to_string();
        }
        match &key.topic_id {
            // 1.1.1: the 群聊, before and after its first message.
            Some(t) if crate::data::is_main_topic(t) => {
                match provider.groups().into_iter().find(|g| g.id == key.group_id) {
                    Some(g) if g.dm_peer.is_none() => fill(
                        crate::copy::topic_rail::CHAT_COMPOSER_PLACEHOLDER,
                        &[(
                            "group",
                            &crate::ui::emoji::clip_units(
                                &crate::views::sidebar::topic_line(&g.name),
                                PLACEHOLDER_GROUP_UNITS,
                            ),
                        )],
                    ),
                    _ => crate::copy::topic_rail::CHAT_COMPOSER_PLACEHOLDER_DM.to_string(),
                }
            }
            Some(t) => match provider.topic(&key.group_id, t) {
                Some(_) if self.v2 && self.working_member().is_some() => {
                    crate::copy::topic_rail::COMPOSER_INTERJECT.to_string()
                }
                Some(_) if self.v2 => crate::copy::topic_rail::COMPOSER_PLACEHOLDER.to_string(),
                Some(topic) => reply_placeholder(&topic.title),
                None => c::PLACEHOLDER.to_string(),
            },
            None => match provider.groups().into_iter().find(|g| g.id == key.group_id) {
                Some(group) if self.v2 => group_page_placeholder(&group.name),
                Some(group) => new_topic_placeholder(&group.name),
                None => c::PLACEHOLDER_NEW_TOPIC.to_string(),
            },
        }
    }

    fn save_text(&self, cx: &Context<Self>) {
        if let Some(key) = &self.key {
            let body = self.text(cx);
            self.services
                .provider
                .save_draft_text(key, body, self.picked.clone());
        }
    }

    /// Re-reads the quote and pending files of the current draft.
    fn refresh_extras(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key.clone() else {
            self.quote = None;
            self.files.clear();
            self.refs.clear();
            return;
        };
        let draft = self.services.provider.draft(&key);
        let rejected = self.services.provider.take_rejected_files(&key);
        if !rejected.is_empty() {
            self.rejected = rejected
                .iter()
                .map(crate::views::files::rejected_text)
                .collect();
        }
        self.files = draft.files;
        self.refs = draft.refs;
        self.quote = draft.quote_of.map(|id| self.quote_chip(&key, id));
        cx.notify();
    }

    fn quote_chip(&self, key: &DraftKey, message_id: MessageId) -> QuoteChip {
        let provider = &self.services.provider;
        let message = key.topic_id.as_ref().and_then(|t| {
            provider
                .messages(&key.group_id, t, RECENT_MESSAGES)
                .messages
                .into_iter()
                .find(|m| m.id == message_id)
        });
        let text = match message {
            Some(m) if m.deleted_at.is_some() => c::QUOTE_DELETED.to_string(),
            Some(m) => {
                let name = provider
                    .member(&m.author_id)
                    .map(|a| a.name)
                    .unwrap_or_else(|| c::UNKNOWN_MEMBER.to_string());
                format!(
                    "{}：{}",
                    fill(c::QUOTING, &[("name", &name)]),
                    model::excerpt(&strip_marks(&m.body), 200)
                )
            }
            None => fill(c::QUOTING, &[("name", c::UNKNOWN_MEMBER)]),
        };
        QuoteChip { message_id, text }
    }

    fn on_changes(&mut self, changes: &Changes, cx: &mut Context<Self>) {
        self.hub_gen = self.hub_gen.wrapping_add(1);
        // §2.15: the queued-message line follows the connection.
        if changes.any(|ch| matches!(ch, Change::Connection)) {
            cx.notify();
        }
        let Some(key) = self.key.clone() else {
            return;
        };
        let draft_changed = changes.any(|ch| matches!(ch, Change::Draft { key: k } if *k == key));
        let quoted_changed = self.quote.is_some()
            && key
                .topic_id
                .as_ref()
                .is_some_and(|t| changes.touches_topic(&key.group_id, t))
            || changes.any(|ch| matches!(ch, Change::Members));
        if draft_changed || (self.quote.is_some() && quoted_changed) {
            self.refresh_extras(cx);
        }
        // A run started or ended: the field says 插一句… only while a
        // member works (the render reads it again).
        if self.v2
            && let Some(t) = &key.topic_id
            && changes.any(|ch| {
                matches!(ch, Change::Runs { group_id, topic_id } if *group_id == key.group_id && topic_id == t)
            })
        {
            cx.notify();
        }
    }

    fn on_text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if text == self.last_text {
            return;
        }
        self.last_text = text.clone();
        self.too_long = false;
        // Typing over a ⌘A selection replaces the text; the chips stay.
        self.chips_selected = false;
        // Keep the @ list as it is while the IME composes (the marked text is
        // pinyin, not a name yet).
        if !self.composing(window, cx) {
            self.update_mention(&text, cx);
        }
        if self.editing.is_some() {
            cx.notify();
            return;
        }
        self.save_text(cx);
        if !text.trim().is_empty()
            && let Some(DraftKey {
                group_id,
                topic_id: Some(topic_id),
            }) = &self.key
            && self.typing.hit(group_id, topic_id, Instant::now())
        {
            self.services.provider.set_typing(group_id, topic_id);
        }
        cx.notify();
    }

    /// The member ids of the 群 this composer writes into.
    fn group_member_ids(&self) -> Vec<MemberId> {
        self.key
            .as_ref()
            .and_then(|k| {
                self.services
                    .provider
                    .groups()
                    .into_iter()
                    .find(|g| g.id == k.group_id)
            })
            .map(|g| g.member_ids)
            .unwrap_or_default()
    }

    fn update_mention(&mut self, text: &str, cx: &mut Context<Self>) {
        let cursor = self.input.read(cx).cursor();
        let Some(query) = model::mention_query(text, cursor) else {
            self.mention = None;
            return;
        };
        let group_members = self.group_member_ids();
        let me = self.services.me();
        let results = model::match_members(
            &self.services.provider.members(),
            &group_members,
            me.as_deref(),
            &query.text,
        );
        // §2.11: with no match the list stays open with a compact Empty
        // (没有匹配的成员) instead of vanishing under the caret.
        let selected = match &self.mention {
            Some(old) if old.query.start == query.start => {
                old.selected.min(results.len().saturating_sub(1))
            }
            _ => 0,
        };
        self.mention = Some(MentionPopup {
            query,
            results,
            selected,
        });
    }

    /// Replaces the `@query` with `@name ` and remembers the member.
    fn pick_mention(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.mention.take() else {
            return;
        };
        let Some(member) = popup.results.get(index).cloned() else {
            return;
        };
        // The text may have moved since the list opened; find the query again.
        let text = self.text(cx);
        let cursor = self.input.read(cx).cursor();
        let Some(query) = model::mention_query(&text, cursor) else {
            return;
        };
        let insert = format!("@{} ", member.name);
        self.input.update(cx, |state, cx| {
            state.set_selected_range(query.start..query.end, cx);
            state.replace(insert.clone(), window, cx);
        });
        if !self.picked.contains(&member.id) {
            self.picked.push(member.id);
        }
        self.last_text = self.text(cx);
        if self.editing.is_none() {
            self.save_text(cx);
        }
        cx.notify();
    }

    // --- key handling (capture phase, before the input sees the key) ---

    fn on_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
            // On macOS the IME gets Enter first and confirms the candidate.
            // If the key still reaches us, confirm it here; never send.
            self.input
                .update(cx, |state, cx| state.unmark_text(window, cx));
            cx.stop_propagation();
            return;
        }
        if action.shift {
            return; // the input adds a line
        }
        cx.stop_propagation();
        if let Some(popup) = &self.mention {
            if popup.results.is_empty() {
                // Nothing to pick: Enter closes the empty list.
                self.mention = None;
                cx.notify();
                return;
            }
            let index = popup.selected;
            self.pick_mention(index, window, cx);
            return;
        }
        self.submit(window, cx);
    }

    fn on_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
            return;
        }
        if let Some(popup) = &self.mention
            && !popup.results.is_empty()
        {
            let index = popup.selected;
            cx.stop_propagation();
            self.pick_mention(index, window, cx);
        }
    }

    fn on_up(&mut self, _: &MoveUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
            return;
        }
        if let Some(popup) = &mut self.mention
            && !popup.results.is_empty()
        {
            let n = popup.results.len();
            popup.selected = (popup.selected + n - 1) % n;
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.editing.is_none() && self.text(cx).is_empty() && self.start_edit(window, cx) {
            cx.stop_propagation();
        }
    }

    fn on_down(&mut self, _: &MoveDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
            return;
        }
        if let Some(popup) = &mut self.mention
            && !popup.results.is_empty()
        {
            popup.selected = (popup.selected + 1) % popup.results.len();
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// The emoji tool: opens the picker, or closes it. A press on the tool
    /// while the picker is open already closed it on mouse down.
    fn toggle_emoji(&mut self, e: &gpui::ClickEvent, cx: &mut Context<Self>) {
        let closed_by_this_press = match (e, self.emoji_closed_at.take()) {
            (gpui::ClickEvent::Mouse(m), Some(at)) => m.down.position == at,
            _ => false,
        };
        if !closed_by_this_press {
            self.emoji_open = !self.emoji_open;
        }
        cx.notify();
    }

    fn on_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        if self.composing(window, cx) {
            return;
        }
        if self.emoji_open {
            self.emoji_open = false;
            cx.stop_propagation();
            cx.notify();
        } else if self.mention.take().is_some() {
            cx.stop_propagation();
            cx.notify();
        } else if self.editing.is_some() {
            cx.stop_propagation();
            self.cancel_edit(window, cx);
        } else if self.quote.is_some() {
            cx.stop_propagation();
            self.remove_quote(cx);
        } else if !self.refs.is_empty() {
            // inc-refs: then the newest chip.
            cx.stop_propagation();
            self.remove_ref(self.refs.len() - 1, cx);
        }
    }

    fn on_paste(&mut self, _: &Paste, _window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() || self.key.is_none() {
            return;
        }
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let files = clipboard_files(item.entries());
        if !files.is_empty() {
            cx.stop_propagation();
            self.attach(files, cx);
        }
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        let files = paths
            .paths()
            .iter()
            .cloned()
            .map(NewFile::Path)
            .collect::<Vec<_>>();
        self.attach(files, cx);
    }

    fn attach(&mut self, files: Vec<NewFile>, cx: &mut Context<Self>) {
        if let Some(key) = &self.key
            && !files.is_empty()
        {
            self.rejected.clear();
            cx.notify();
            self.services.provider.attach_files(key, files);
        }
    }

    /// The 添加文件 button: picks files with the system dialog.
    pub fn pick_files(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let files = paths.into_iter().map(NewFile::Path).collect();
                let _ = this.update(cx, |this, cx| this.attach(files, cx));
            }
        })
        .detach();
    }

    fn remove_file(&mut self, file_id: &str, cx: &mut Context<Self>) {
        if let Some(key) = &self.key {
            self.services.provider.remove_file(key, file_id);
        }
        cx.notify();
    }

    fn remove_quote(&mut self, cx: &mut Context<Self>) {
        self.quote = None;
        if let Some(key) = &self.key {
            self.services.provider.set_quote(key, None);
        }
        cx.notify();
    }

    // --- edit mode ---

    /// Starts editing my last message of the open topic. False when there is none.
    fn start_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(DraftKey {
            group_id,
            topic_id: Some(topic_id),
        }) = self.key.clone()
        else {
            return false;
        };
        let Some(me) = self.services.me() else {
            return false;
        };
        let window_msgs = self
            .services
            .provider
            .messages(&group_id, &topic_id, RECENT_MESSAGES);
        let Some(message) = model::last_editable(&window_msgs.messages, &me).cloned() else {
            return false;
        };
        self.editing = Some(EditTarget {
            group_id,
            message_id: message.id,
        });
        self.mention = None;
        self.set_text(&message.body, window, cx);
        self.update_placeholder(window, cx);
        cx.notify();
        true
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.mention = None;
        self.too_long = false;
        // The composer was empty when the edit started; the draft keeps the rest.
        let body = self
            .key
            .as_ref()
            .map(|k| self.services.provider.draft(k).body)
            .unwrap_or_default();
        self.set_text(&body, window, cx);
        self.update_placeholder(window, cx);
        cx.notify();
    }

    // --- sending ---

    /// Sends the text (or saves the edit), or starts a topic when none is open.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.key.clone() else {
            return;
        };
        let body = self.text(cx).trim().to_string();
        if body.chars().count() > MAX_BODY_CHARS {
            self.too_long = true;
            cx.notify();
            return;
        }
        let provider = self.services.provider.clone();
        if let Some(edit) = self.editing.clone() {
            if body.is_empty() {
                return;
            }
            provider.edit(&edit.group_id, &edit.message_id, body);
            self.cancel_edit(window, cx);
            return;
        }
        if body.is_empty() && self.files.is_empty() && self.refs.is_empty() {
            return;
        }
        let members = provider.members();
        let mentions =
            model::resolve_mentions(&body, &self.picked, &members, &self.group_member_ids());
        let files: Vec<_> = self.files.iter().map(|f| f.id.clone()).collect();
        let title =
            model::topic_title(&body).or_else(|| self.files.first().map(|f| f.name.clone()));
        let quote_of = self.quote.as_ref().map(|q| q.message_id.clone());
        // inc-refs: the chips go out as `blockRefs`.
        let refs: Vec<_> = self.refs.iter().map(|r| r.input.clone()).collect();

        // Clear first: opening the new topic below saves the old draft.
        let picked = std::mem::take(&mut self.picked);
        let quote = self.quote.take();
        self.files.clear();
        self.refs.clear();
        self.rejected.clear();
        self.mention = None;
        self.set_text("", window, cx);

        match key.topic_id.clone() {
            Some(topic_id) => {
                self.typing.reset(&key.group_id, &topic_id);
                provider.send_with_refs(
                    SendRequest {
                        group_id: key.group_id.clone(),
                        topic_id,
                        body,
                        mentions,
                        quote_of,
                    },
                    &key,
                    files,
                    refs,
                );
                provider.clear_draft(&key);
            }
            None => {
                let group_id = key.group_id.clone();
                let before = crate::views::nav::new_topic::topic_ids(provider.as_ref(), &group_id);
                provider.start_topic_with_files(
                    StartTopicRequest {
                        quote_of,
                        group_id: group_id.clone(),
                        title,
                        body: body.clone(),
                        mentions,
                    },
                    &key,
                    files,
                );
                // Open the 话题 this start made (another one of the 群 may be
                // newer, or still uploading its files).
                match crate::views::nav::new_topic::started_topic(
                    provider.as_ref(),
                    &group_id,
                    &before,
                ) {
                    Some(topic) => {
                        provider.clear_draft(&key);
                        self.services
                            .nav
                            .update(cx, |nav, cx| nav.open_topic(group_id, topic, cx));
                    }
                    // The start was refused: the typed text goes back in the
                    // field and its draft stays, nothing else opens.
                    None => {
                        self.picked = picked;
                        self.quote = quote;
                        self.set_text(&body, window, cx);
                    }
                }
            }
        }
        cx.notify();
    }
}

/// Text without Markdown emphasis marks, for one-line previews.
fn strip_marks(body: &str) -> String {
    body.replace("**", "")
        .replace("~~", "")
        .replace('`', "")
        .lines()
        .map(|l| l.trim_start_matches(['#', '>', ' ']))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Files and images on the clipboard (a copied Finder file, a screenshot).
///
/// Text that comes with a picture of itself is text: cells copied from a spreadsheet
/// and text copied from an office program carry both on Windows, and the Mac's
/// pasteboard hands over only the text then. No file is returned, so the field pastes
/// the text.
fn clipboard_files(entries: &[ClipboardEntry]) -> Vec<NewFile> {
    let has_files = entries
        .iter()
        .any(|e| matches!(e, ClipboardEntry::ExternalPaths(_)));
    let has_text = entries
        .iter()
        .any(|e| matches!(e, ClipboardEntry::String(s) if !s.text().trim().is_empty()));
    if has_text && !has_files {
        return Vec::new();
    }
    let mut files = Vec::new();
    for entry in entries {
        match entry {
            ClipboardEntry::ExternalPaths(paths) => {
                files.extend(paths.paths().iter().cloned().map(NewFile::Path));
            }
            ClipboardEntry::Image(image) => files.push(clipboard_image(image)),
            ClipboardEntry::String(_) => {}
        }
    }
    files
}

/// A picture from the clipboard as a file to send. Windows hands a clipboard bitmap
/// over as an uncompressed BMP: it is sent as the PNG a screenshot is on the Mac.
fn clipboard_image(image: &gpui::Image) -> NewFile {
    if image.format == gpui::ImageFormat::Bmp
        && let Some(png) = crate::ui::clipboard::png_of_bmp(image.bytes())
    {
        return NewFile::Image {
            mime: gpui::ImageFormat::Png.mime_type().to_string(),
            extension: gpui::ImageFormat::Png.extension().to_string(),
            bytes: png.into(),
        };
    }
    NewFile::Image {
        mime: image.format.mime_type().to_string(),
        extension: image.format.extension().to_string(),
        bytes: image.bytes.clone().into(),
    }
}

/// A Markdown format the format bar and ⌘B / ⌘I / ⌘⇧X apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Bold,
    Italic,
    Strike,
    Link,
    Numbered,
    Bulleted,
    Quote,
    Code,
}

impl Format {
    const ALL: [Format; 8] = [
        Format::Bold,
        Format::Italic,
        Format::Strike,
        Format::Link,
        Format::Numbered,
        Format::Bulleted,
        Format::Quote,
        Format::Code,
    ];

    fn glyph(self) -> Sym {
        match self {
            Format::Bold => Sym::Bold,
            Format::Italic => Sym::Italic,
            Format::Strike => Sym::Strikethrough,
            Format::Link => Sym::Link,
            Format::Numbered => Sym::NumberedList,
            Format::Bulleted => Sym::List,
            Format::Quote => Sym::Quote,
            Format::Code => Sym::Code,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Format::Bold => c::BOLD,
            Format::Italic => c::ITALIC,
            Format::Strike => c::STRIKE,
            Format::Link => c::LINK,
            Format::Numbered => c::NUMBERED,
            Format::Bulleted => c::BULLETED,
            Format::Quote => c::QUOTE_BLOCK,
            Format::Code => c::CODE,
        }
    }
}

impl ComposerView {
    /// Applies a format to the selection: inline marks wrap it, block
    /// formats prefix its first line.
    fn apply_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        let range = self.input.read(cx).selected_range();
        let range = range.start.min(text.len())..range.end.min(text.len());
        let selected = text.get(range.clone()).unwrap_or_default().to_string();
        let edit = model::format_edit(&text, range, &selected, model_format(format));
        self.input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(edit.range.clone(), cx);
            state.replace(edit.insert.clone(), window, cx);
            if let Some(caret) = edit.select.clone() {
                state.set_selected_range(caret, cx);
            }
        });
        self.on_text_changed(window, cx);
    }

    /// 回复 on a message of the open 话题: put its quote chip on the draft,
    /// @ its sender (`author_id`, unless the draft already does) and focus
    /// the field. A message of another 话题 is ignored.
    pub fn quote_message(
        &mut self,
        group_id: &str,
        topic_id: &str,
        message_id: MessageId,
        author_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.key.clone() else {
            return;
        };
        if key.group_id != group_id || key.topic_id.as_deref() != Some(topic_id) {
            return;
        }
        self.services.provider.set_quote(&key, Some(message_id));
        self.refresh_extras(cx);
        self.focus_at_end(window, cx);
        let Some(author_id) = author_id else {
            return;
        };
        let name = self
            .services
            .provider
            .members()
            .into_iter()
            .find(|m| m.id == author_id)
            .map(|m| m.name);
        if let Some(name) = name
            && !self.text(cx).contains(&format!("@{name}"))
        {
            self.mention_member(author_id, window, cx);
        }
    }

    /// A click on a sender's avatar: types `@name ` at the caret (after a
    /// space when the caret follows a word), remembers the member for the
    /// send and focuses the field.
    pub fn mention_member(&mut self, member_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.key.is_none() {
            return;
        }
        let Some(member) = self
            .services
            .provider
            .members()
            .into_iter()
            .find(|m| m.id == member_id)
        else {
            return;
        };
        let text = self.text(cx);
        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        // An unfocused field puts the mention at the end of the draft.
        let cursor = if focused {
            self.input.read(cx).cursor()
        } else {
            text.len()
        };
        let before = text[..cursor.min(text.len())].chars().last();
        let lead = if before.is_some_and(|c| !c.is_whitespace()) {
            " "
        } else {
            ""
        };
        let insert = format!("{lead}@{} ", member.name);
        self.input.update(cx, |state, cx| {
            state.focus(window, cx);
            if !focused {
                state.set_selected_range(text.len()..text.len(), cx);
            }
            state.replace(insert, window, cx);
        });
        if !self.picked.contains(&member.id) {
            self.picked.push(member.id);
        }
        self.mention = None;
        self.last_text = self.text(cx);
        if self.editing.is_none() {
            self.save_text(cx);
        }
        cx.notify();
    }

    /// 重新编辑 a message I recalled in the open 话题: its text goes back
    /// into the field (after what is there, on a new line) with its
    /// mentions, and the field takes the focus.
    pub fn restore_recalled(
        &mut self,
        group_id: &str,
        topic_id: &str,
        body: &str,
        mentions: &[MemberId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.key.clone() else {
            return;
        };
        if key.group_id != group_id
            || key.topic_id.as_deref() != Some(topic_id)
            || self.editing.is_some()
        {
            return;
        }
        let current = self.text(cx);
        let text = if current.trim().is_empty() {
            body.to_string()
        } else {
            format!("{}\n{body}", current.trim_end())
        };
        self.set_text(&text, window, cx);
        for id in mentions {
            if !self.picked.contains(id) {
                self.picked.push(id.clone());
            }
        }
        self.mention = None;
        self.save_text(cx);
        self.focus_at_end(window, cx);
        cx.notify();
    }

    /// The caret into the field, at the end of the draft.
    pub fn focus_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_at_end(window, cx);
    }

    fn focus_at_end(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.text(cx).len();
        self.input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(len..len, cx);
        });
    }

    /// Types `text` at the caret and focuses the field (`@` opens the @ list).
    pub fn insert_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.replace(text.to_string(), window, cx);
        });
        self.on_text_changed(window, cx);
    }

    fn on_format_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = &event.keystroke;
        // ⌘B on the Mac, Ctrl+B elsewhere: the command key alone (with ⇧ for
        // strikethrough), never together with the other one or with ⌥.
        let (command, other) = if cfg!(target_os = "macos") {
            (k.modifiers.platform, k.modifiers.control)
        } else {
            (k.modifiers.control, k.modifiers.platform)
        };
        if !command || other || k.modifiers.alt {
            return;
        }
        let format = match (k.key.as_str(), k.modifiers.shift) {
            ("b", false) => Format::Bold,
            ("i", false) => Format::Italic,
            ("x", true) => Format::Strike,
            _ => return,
        };
        cx.stop_propagation();
        self.apply_format(format, window, cx);
    }

    fn render_chip(
        &self,
        id: ElementId,
        glyph: Sym,
        text: String,
        on_remove: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // A quiet attachment row (NATIVE.md rule 4: no pills): `fill`,
        // radius 6, 24 pt, Callout text, a borderless remove `xmark`.
        let k = ui::native::native_colors(cx);
        let selection = gpui_component::ActiveTheme::theme(&**cx).selection;
        div()
            .flex()
            .items_center()
            .gap(space::S4)
            .max_w(px(360.))
            .h(px(24.))
            .pl(space::S6)
            .pr(px(2.))
            .rounded(crate::ui::native::tokens::radius::ITEM)
            .bg(k.fill)
            // ⌘A: the chip takes the text selection's fill with the text.
            .when(self.chips_selected, |d| d.bg(selection))
            .n_callout()
            .text_color(k.label)
            .child(ui::sym(glyph, ui::SymSize::INLINE_SMALL, k.secondary))
            .child(div().min_w(px(0.)).one_line().child(text))
            .child(
                // The kit's square is 32; inside the 24 chip the hover must
                // stay a 20 square, 2 in from the chip's edge.
                ui::native::icon_button_bare(id, Sym::Close, ui::native::IconSize::Regular)
                    .with_size(px(20.))
                    .size(px(20.))
                    .rounded(crate::ui::native::tokens::radius::ITEM)
                    .icon(ui::button_glyph(Sym::Close, px(11.), px(20.)))
                    .named(c::REMOVE)
                    .on_click(cx.listener(move |this, _, _, cx| on_remove(this, cx))),
            )
    }

    /// Left edge of the @ list inside the composer: 8 left of the `@`
    /// being typed (§2.11: caret x − 8), kept inside the composer.
    fn mention_left(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Pixels {
        let anchor = self.anchor.get();
        let Some(popup) = &self.mention else {
            return px(0.);
        };
        let Some((caret, _)) = self.input.read(cx).cursor_layout() else {
            return px(0.);
        };
        let typed: SharedString = format!("@{}", popup.query.text).into();
        let style = window.text_style();
        let run = gpui::TextRun {
            len: typed.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let width = window
            .text_system()
            .shape_line(typed, theme::type_scale::BODY.0, &[run], None)
            .width;
        let at = caret.origin.x - width - anchor.origin.x - space::S8;
        let max = (anchor.size.width - theme::size::MENTION_POPUP_WIDTH).max(px(0.));
        at.max(px(0.)).min(max)
    }

    fn render_mentions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let popup = self.mention.as_ref()?;
        // The mention popup (§2.11): the kit menu surface (radius 8, p 4,
        // border, shadow md), w 320, a GroupLabel, 32 rows (px 8, radius 6,
        // avatar 16, gap 8, name 14 foreground, 岗位 14 muted that cuts
        // first), at most 8 rows before it scrolls. The chosen row is the
        // muted fill with foreground text (D10), never inverted.
        let k = ui::native::native_colors(cx);
        let left = self.mention_left(window, cx);
        let rows = popup.results.iter().enumerate().map(|(i, m)| {
            let active = i == popup.selected;
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "mention-{}",
                    m.id
                ))))
                .flex_none()
                .h(metrics::MENU_ROW)
                .px(metrics::MENU_ROW_PAD)
                .rounded(metrics::MENU_ROW_RADIUS)
                .flex()
                .items_center()
                .gap(space::S8)
                .when(active, |el| el.bg(k.fill_hover))
                .hover(|el| el.bg(k.fill_hover))
                .child(ui::MemberAvatar::new(
                    Some(m),
                    ui::native::tokens::avatar::XS,
                ))
                .child(
                    div()
                        .flex_shrink(1.)
                        .min_w(px(0.))
                        .n_body()
                        .text_color(k.label)
                        .one_line()
                        .child(m.name.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .n_body()
                        .text_color(k.secondary)
                        .one_line()
                        .children(m.role.clone()),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.pick_mention(i, window, cx)))
        });
        let empty = popup.results.is_empty().then(|| {
            div()
                .h(metrics::MENU_ROW)
                .px(metrics::MENU_ROW_PAD)
                .flex()
                .items_center()
                .child(ui::native::EmptyLine::new(c::MENTION_EMPTY).icon(Sym::Search))
        });
        // The GroupLabel, 8 rows and the surface padding and border.
        let max_h = ui::native::tokens::height::MENU_LABEL
            + metrics::MENU_ROW * model::MAX_MENTION_RESULTS as f32
            + metrics::MENU_PAD * 2.
            + px(2.);
        Some(
            ui::native::menu_surface(cx)
                .id("mention-popup")
                .absolute()
                .left(left)
                .bottom(relative(1.))
                .mb(space::S8)
                .w(theme::size::MENTION_POPUP_WIDTH)
                .max_h(max_h)
                .overflow_y_scroll()
                .child(ui::native::menu_label(
                    crate::copy::nav::SECTION_MEMBERS,
                    cx,
                ))
                .children(rows)
                .children(empty),
        )
    }

    fn render_emoji(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.emoji_open {
            return None;
        }
        // Appears at once, like the reaction picker and the menus (one kit
        // for every popover; no layout property animates).
        Some(
            ui::menu_surface(cx)
                .id("emoji-picker")
                .absolute()
                .left(px(72.))
                .bottom(relative(1.))
                .mb(space::S8)
                .w(ui::emoji::picker_width())
                .flex_row()
                .flex_wrap()
                .on_mouse_down_out(cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    // A press on the emoji tool closes here; its click then
                    // must not open the picker again.
                    this.emoji_open = false;
                    this.emoji_closed_at = Some(e.position);
                    cx.notify();
                }))
                .children(ui::emoji::EMOJI.iter().enumerate().map(|(i, e)| {
                    ui::emoji::picker_cell(("emoji", i), e, cx).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.emoji_open = false;
                            this.insert_text(e, window, cx);
                        },
                    ))
                })),
        )
    }
}

fn model_format(f: Format) -> model::Format {
    match f {
        Format::Bold => model::Format::Wrap("**"),
        Format::Italic => model::Format::Wrap("_"),
        Format::Strike => model::Format::Wrap("~~"),
        Format::Code => model::Format::Wrap("`"),
        Format::Link => model::Format::Link,
        Format::Numbered => model::Format::Line("1. "),
        Format::Bulleted => model::Format::Line("- "),
        Format::Quote => model::Format::Line("> "),
    }
}

/// The composers painted in the main window's current frame (T-04).
#[derive(Default)]
struct ToastFloor {
    /// The highest composer top, from the window's bottom.
    painted: gpui::Pixels,
}

impl gpui::Global for ToastFloor {}

/// §2.16, T-04: pushed toasts end 16 above every composer on screen, with
/// or without the focus, so a toast never covers Send. A composer box
/// calls this as it paints, with its top.
pub fn floor_painted(top: gpui::Pixels, window: &Window, cx: &mut gpui::App) {
    let height = window.viewport_size().height - top;
    if height <= px(0.) {
        return;
    }
    let floor = cx.default_global::<ToastFloor>();
    floor.painted = floor.painted.max(height);
    if height > toast_floor(cx) {
        apply_floor(height, cx);
    }
}

/// The floor the toasts of this app rest on now.
fn toast_floor(cx: &gpui::App) -> gpui::Pixels {
    use gpui_component::ActiveTheme as _;
    cx.theme().notification.margins.bottom - crate::theme::space::S16
}

/// Sets the floor, also when the process-wide value already matches (a
/// second app in the same process, as in the tests).
fn apply_floor(height: gpui::Pixels, cx: &mut gpui::App) {
    crate::ui::overlay::set_toast_floor(height, cx);
    if toast_floor(cx) != height {
        gpui_component::Theme::global_mut(cx)
            .notification
            .margins
            .bottom = crate::theme::space::S16 + height;
        cx.refresh_windows();
    }
}

/// Each main-window frame: the toasts rest on the composers painted in the
/// last one, and go back down when none was (a page with no composer).
pub fn floor_frame(cx: &mut gpui::App) {
    let painted = std::mem::take(&mut cx.default_global::<ToastFloor>().painted);
    if painted != toast_floor(cx) {
        apply_floor(painted, cx);
    }
}

impl ComposerView {
    /// The text field's focus (a region of the window, F6).
    pub fn input_focus(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field_focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        self.sync_chip_selection(field_focused, cx);
        let wk = (
            self.v2,
            self.editing.is_some(),
            self.key.clone(),
            self.hub_gen,
        );
        if self.working_key.as_ref() != Some(&wk) {
            let working = self.working_member();
            if working != self.working {
                self.working = working;
                self.placeholder_stale = true;
            }
            self.working_key = Some(wk);
        }
        if std::mem::take(&mut self.placeholder_stale) {
            self.update_placeholder(window, cx);
        }
        // The v2 style: the 话题 page's, and the 群 page's (Group.dc.html),
        // which starts a 话题 with the same two tools and Jojo's hint.
        let group_v2 = self.v2 && self.key.as_ref().is_some_and(|k| k.topic_id.is_none());
        let topic_v2 = self.v2 && self.key.as_ref().is_some_and(|k| k.topic_id.is_some());
        let v2 = topic_v2 || group_v2;
        if v2 {
            return self.render_native(group_v2, window, cx);
        }
        let colors = theme::colors(cx);
        let enabled = self.key.is_some();
        let editing = self.editing.is_some();
        let new_topic = !editing && self.key.as_ref().is_some_and(|k| k.topic_id.is_none());
        // The placeholder already says the first line is the title; once
        // there is text, the line shows the title it makes.
        let title_line = new_topic
            .then(|| model::topic_title(&self.last_text))
            .flatten()
            .map(|title| fill(c::NEW_TOPIC_TITLE, &[("title", &title)]));
        let quote = (!editing).then(|| self.quote.clone()).flatten();
        let files = if editing {
            Vec::new()
        } else {
            self.files.clone()
        };
        // inc-refs: the reference chips sit with the quote and the files.
        let ref_chips = if editing {
            Vec::new()
        } else {
            self.render_refs(cx)
        };
        let has_chips = quote.is_some() || !files.is_empty() || !ref_chips.is_empty();

        let mut chips = div().flex().flex_wrap().gap(space::S6);
        if let Some(q) = quote {
            chips = chips.child(self.render_chip(
                "quote-remove".into(),
                Sym::Quote,
                q.text,
                |this, cx| this.remove_quote(cx),
                cx,
            ));
        }
        // §2.17: at most 2 rows of reference chips, the rest fold into "+N".
        let ref_labels: Vec<String> = self.refs.iter().map(|r| r.input.label.clone()).collect();
        chips = chips.children(crate::views::refs::chips::capped(ref_chips, &ref_labels));
        for file in files {
            let id = file.id.clone();
            chips = chips.child(self.render_chip(
                ElementId::Name(SharedString::from(format!("file-remove-{}", file.id))),
                Sym::Attach,
                file.name,
                move |this, cx| this.remove_file(&id, cx),
                cx,
            ));
        }

        let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
        let has_text = !self.last_text.trim().is_empty() || has_chips;
        let send = ui::send_button(
            "send",
            has_text && enabled,
            if editing {
                crate::copy::common::SAVE
            } else {
                c::SEND_HINT
            },
            cx,
        )
        .when(editing, |b| {
            b.icon(ui::button_glyph(
                Sym::Check,
                theme::icon::HEADER,
                theme::size::ICON_BUTTON,
            ))
        })
        // v2: a round send button (Topic.dc.html).
        .when(v2, |b| b.rounded(theme::size::ICON_BUTTON / 2.))
        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));

        // XSmall drops the editor's own inset; the shell pads the text 12 top
        // and 14 at the sides (DESIGN.md §7.2).
        let editor = ui::placeholder_input(
            Textarea::new(&self.input)
                .appearance(false)
                .xsmall()
                .p_0()
                .t_body()
                .disabled(!enabled),
            window,
            cx,
        );
        #[allow(unused_mut)]
        let mut shell = ui::ComposerShell::new(
            "composer-box",
            div()
                .relative()
                .w_full()
                .capture_action(cx.listener(Self::on_enter))
                .capture_action(cx.listener(Self::on_tab))
                .capture_action(cx.listener(Self::on_up))
                .capture_action(cx.listener(Self::on_down))
                .capture_action(cx.listener(Self::on_escape))
                .capture_action(cx.listener(Self::on_paste))
                .capture_key_down(cx.listener(Self::on_format_key))
                .capture_key_down(cx.listener(Self::on_chips_key))
                .capture_action(cx.listener(Self::on_backspace))
                .capture_action(cx.listener(Self::on_delete))
                .capture_action(cx.listener(Self::on_select_all))
                .child(editor),
        )
        .focused(focused && enabled)
        .disabled(!enabled)
        .tool(
            ui::composer_tool(
                "attach",
                if v2 { Sym::Attach } else { Sym::Plus },
                c::ATTACH,
            )
            .disabled(!enabled || editing)
            .on_click(cx.listener(|this, _, _, cx| this.pick_files(cx))),
        )
        .tool(
            ui::composer_tool("mention", Sym::Mention, c::MENTION)
                .disabled(!enabled)
                .on_click(cx.listener(|this, _, window, cx| this.insert_text("@", window, cx))),
        );
        if !v2 {
            shell = shell
                .tool(
                    ui::composer_tool("emoji", Sym::Emoji, c::EMOJI)
                        .disabled(!enabled)
                        .when(self.emoji_open, |b| b.selected(true))
                        .on_click(cx.listener(|this, e: &gpui::ClickEvent, _, cx| {
                            this.toggle_emoji(e, cx);
                        })),
                )
                .tool(
                    ui::composer_tool("format", Sym::TextFormat, c::FORMAT)
                        .disabled(!enabled)
                        .when(self.format_open, |b| b.selected(true))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.format_open = !this.format_open;
                            cx.notify();
                        })),
                );
        }
        // While a member works: `Forge 会在下一步前看到` after the tools.
        if topic_v2
            && !editing
            && let Some(name) = &self.working
        {
            shell = shell.tool(
                div()
                    .h(theme::size::ICON_BUTTON)
                    .ml(space::S6)
                    .min_w_0()
                    .flex()
                    .items_center()
                    .t_meta()
                    .text_color(colors.ink_3)
                    .child(div().min_w_0().one_line().child(fill(
                        crate::copy::topic_rail::COMPOSER_NEXT_STEP,
                        &[("name", name)],
                    ))),
            );
        }
        let helper = group_v2
            .then(|| self.services.provider.side_chat_default_member())
            .flatten()
            .map(|id| crate::views::shell::member_name(&self.services, &id))
            .filter(|n| !n.is_empty());
        let send: gpui::AnyElement = if group_v2 && !editing {
            // Jojo 会先看一眼，再交给合适的成员 beside the send button.
            div()
                .flex()
                .items_center()
                .gap(space::S6)
                .children(helper.map(|name| {
                    div()
                        .pr(space::S8)
                        .t_meta()
                        .text_color(colors.ink_3)
                        .child(fill(
                            crate::copy::group_page::GROUP_PAGE_COMPOSER_HINT,
                            &[("name", &name)],
                        ))
                }))
                .child(send)
                .into_any_element()
        } else if topic_v2 && !editing && self.working.is_some() {
            send.into_any_element()
        } else if topic_v2 && !editing && focused {
            // 只想问问？ ⌘; 单独问: opens the side chat (nothing goes to the
            // 话题). Only while the composer has focus, so the empty box at
            // rest is just the field and its tools.
            div()
                .flex()
                .items_center()
                .gap(space::S6)
                .child(
                    div()
                        .id("composer-side-chat")
                        .flex()
                        .items_center()
                        .gap(space::S6)
                        .pr(space::S8)
                        .t_meta()
                        .text_color(colors.ink_3)
                        .child(crate::copy::topic_rail::JUST_ASK)
                        .child(
                            div()
                                .px(px(5.))
                                .rounded(crate::ui::native::tokens::radius::ITEM)
                                .bg(colors.sunken)
                                .text_color(colors.ink_2)
                                .t_mono()
                                .text_size(crate::ui::native::tokens::text::META.0)
                                .line_height(px(18.))
                                .child(crate::copy::topic_rail::SIDE_CHAT_KEY),
                        )
                        .child(crate::copy::topic_rail::TITLE_SIDE_CHAT)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.services
                                .nav
                                .update(cx, |nav, cx| nav.toggle_side_chat(None, cx));
                        })),
                )
                .child(send)
                .into_any_element()
        } else {
            send.into_any_element()
        };
        shell = shell.send(send);
        if self.format_open && enabled {
            shell =
                shell.format_bar(
                    Format::ALL
                        .iter()
                        .map(|&f| {
                            ui::composer_tool(
                                ElementId::Name(format!("fmt-{f:?}").into()),
                                f.glyph(),
                                f.label(),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_format(f, window, cx)
                            }))
                            .into_any_element()
                        })
                        .collect(),
                );
        }
        if editing {
            shell = shell.above(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .t_small()
                    .child(div().semibold().text_color(colors.text_1).child(c::EDITING))
                    .child(
                        ui::native::push_button(
                            "cancel-edit",
                            crate::copy::common::CANCEL,
                            ui::native::PushStyle::Ghost,
                            ui::native::PushSize::Small,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_edit(window, cx))),
                    ),
            );
        }
        if let Some(line) = title_line {
            shell = shell.above(
                div()
                    .t_small()
                    .text_color(colors.text_2)
                    .one_line()
                    .child(line),
            );
        }
        if has_chips {
            shell = shell.above(chips);
        }
        if self.too_long {
            shell = shell.above(
                div()
                    .t_meta()
                    .text_color(colors.danger_text)
                    .child(c::TOO_LONG),
            );
        }
        for line in &self.rejected {
            shell = shell.above(
                div()
                    .t_meta()
                    .text_color(colors.danger_text)
                    .child(line.clone()),
            );
        }

        let anchor = self.anchor.clone();
        div()
            .id("composer")
            .flex_none()
            .when(!v2, |el| {
                el.px(theme::CONTENT_GUTTER)
                    .pb(space::S16)
                    .pt(space::S8)
                    .bg(colors.content)
            })
            .on_drop(
                cx.listener(|this, paths: &ExternalPaths, _, cx| this.on_drop_paths(paths, cx)),
            )
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(colors.hover))
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(shell)
                    .child(
                        gpui::canvas(
                            move |bounds, window, cx| {
                                anchor.set(bounds);
                                floor_painted(bounds.top(), window, cx);
                            },
                            |_, _, _, _| {},
                        )
                        // At the box's top-left: an absolute child with no
                        // inset sits at its flow place (the box's bottom).
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .children(self.render_mentions(window, cx))
                    .children(self.render_emoji(cx)),
            )
            .into_any_element()
    }
}
