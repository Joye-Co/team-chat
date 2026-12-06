//! The v2 timeline style of the 话题 page (NATIVE.md §9.2): the full content
//! width with 24 pt side insets and message text at most 680 pt; 28 pt
//! avatars; the sender name in Headline with 岗位 and time as one
//! `secondary` run; centered day separators without rules; file rows on
//! `fill`; and three rows built from the messages themselves:
//!
//! - a quiet one-line routing row (`Jojo 转给了 Forge`) for a hand-off;
//! - a quiet one-line decision row (`Joye 选了「…」`) for a message that
//!   made a decision of the 话题;
//! - the done card of a result message (radius 12 on `fill`, no border):
//!   title, why, facts as symbol + text runs, and rows to the change and
//!   the 产出 with a trailing `arrow.up.forward`.
//!
//! The topic track owns this file; `row.rs` calls it only when the view is
//! in the v2 style.

use chrono::Datelike as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, SharedString, StatefulInteractiveElement as _, Styled, div,
    prelude::FluentBuilder as _, px,
};

use super::{TimelineView, model};
use crate::{
    app::RightPane,
    copy::{fill, topic_rail as c},
    data::{FileAttachment, Member, Message, RunStatus, v2::ChangeState, v2::Proof},
    markdown,
    theme::{Type as _, space},
    ui::{
        self, Sym,
        native::{NativeType as _, native_colors},
    },
    views::{
        files::{OpenAction, open_file, size_text},
        topic_rail::{kind_text, media_time},
    },
};

/// The v2 gutter: the message avatar is 32 (COMPLETENESS.md D7).
pub const GUTTER: Pixels = crate::ui::native::tokens::avatar::MD;
/// The column of a v2 timeline (and of the pinned card and composer).
pub const COLUMN: Pixels = px(720.);
/// Trailing padding of the v2 column (the 24 gutter).
pub const SIDE: Pixels = crate::ui::native::tokens::space::S24;
// --- v12/fx-topic: one leading content inset (coordinator decision) ---
/// The shared leading inset (COMPLETENESS.md §2.1, F28): the toolbar
/// title, transcript avatars, the decision bar and the composer start at
/// the gutter, 24 from the page column (x 288); message text starts at the
/// text column, gutter + 32 + 12 (x 332).
pub const LEADING: Pixels = crate::ui::native::tokens::space::S24;
// --- end v12/fx-topic ---
/// The one in-thread width (§2.4, §2.17, F19): message bodies, cards,
/// attachments, plan cards and embeds are min(640, text column).
pub const TEXT_MAX: Pixels = crate::ui::native::tokens::layout::IN_THREAD;

/// The date divider label: `11月3日 周一`.
pub fn date_label(at: crate::data::Millis) -> String {
    date_label_for_day(model::local_day(at))
}

/// [`date_label`] for an already-computed local `NaiveDate`.
pub fn date_label_for_day(day: Option<chrono::NaiveDate>) -> String {
    let Some(day) = day else {
        return String::new();
    };
    let w = crate::copy::weekday(day.weekday());
    fill(
        c::DATE_FULL,
        &[
            ("m", &day.month().to_string()),
            ("d", &day.day().to_string()),
            ("w", w),
        ],
    )
}

/// The day separator (§2.17, F57): a 1 px border rule from the gutter
/// (x 288) to the column's end, with the label 12 medium muted centered on
/// the background (px 8). 24 above, 16 below.
pub fn date_divider(at: crate::data::Millis, first: bool, cx: &App) -> AnyElement {
    rule_divider(date_label(at), first, cx)
}

/// [`date_divider`] with `mark` laid over the label line (the sticky date
/// reads where it paints).
#[allow(dead_code)]
pub fn date_divider_marked(at: crate::data::Millis, mark: AnyElement, cx: &App) -> AnyElement {
    divider(date_label(at), false, Some(mark), cx)
}

/// [`date_divider_marked`] for a preformatted `label`.
pub fn date_divider_labeled(
    label: impl Into<SharedString>,
    mark: AnyElement,
    cx: &App,
) -> AnyElement {
    divider(label, false, Some(mark), cx)
}

/// The one divider recipe of a thread (§2.17): the date and `新消息` both
/// draw it, so the thread has one divider look.
pub fn rule_divider(label: impl Into<SharedString>, first: bool, cx: &App) -> AnyElement {
    divider(label, first, None, cx)
}

fn divider(
    label: impl Into<SharedString>,
    first: bool,
    mark: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let k = native_colors(cx);
    let rule = || div().flex_1().h(px(1.)).bg(k.separator);
    div()
        .w_full()
        // The row wrapper insets by 16 each side; the 8 here (the rows'
        // ROW_INSET) puts the rule's start on the gutter, x 288.
        .px(space::S8)
        .when(!first, |el| el.mt(space::S24))
        .mb(space::S16)
        .relative()
        .flex()
        .items_center()
        .children(mark)
        .child(rule())
        .child(
            div()
                .flex_none()
                .px(space::S8)
                .n_section()
                .n_figures()
                .text_color(k.secondary)
                .child(label.into()),
        )
        .child(rule())
        .into_any_element()
}

/// The other member a hand-off message routes to: the message is only
/// `转给 @名字` (with punctuation).
pub fn routed_to<'a>(message: &Message, members: &'a [Member]) -> Option<&'a Member> {
    let mut rest = message.body.trim().to_string();
    let target = members
        .iter()
        .filter(|m| m.id != message.author_id && !m.name.is_empty())
        .find(|m| rest.contains(&format!("@{}", m.name)))?;
    rest = rest.replace(&format!("@{}", target.name), "");
    let rest: String = rest
        .chars()
        .filter(|ch| !ch.is_whitespace() && !"。.，,！!".contains(*ch))
        .collect();
    (rest == "转给" || rest == "交给").then_some(target)
}

/// The title line and the rest of a result message whose first line is
/// bold (`**改好了：重连后不再重复**`).
pub fn result_parts(body: &str) -> Option<(String, String)> {
    let body = body.trim();
    let (first, rest) = body.split_once('\n').unwrap_or((body, ""));
    let first = first.trim();
    let title = first.strip_prefix("**")?.strip_suffix("**")?.trim();
    (!title.is_empty()).then(|| (title.to_string(), rest.trim().to_string()))
}

/// A v2 row that replaces a whole message: it carries its own header, so it
/// never joins or continues an author group (§7.6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Special {
    /// `Jojo 转给了 Forge`.
    Routed(String),
    /// `Joye 选了「…」`.
    Decision(String),
    /// A member's result with its proof.
    Done {
        title: String,
        rest: String,
        proof: Vec<Proof>,
    },
}

impl TimelineView {
    /// Scrolls to a message of the open 话题 and highlights it (看问题).
    fn show_message(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(m) = self.messages.iter().find(|m| m.id == id).cloned() else {
            return;
        };
        self.services.nav.update(cx, |nav, cx| {
            nav.open_message(m.group_id, m.topic_id, m.id, m.created_seq, cx)
        });
    }

    /// The question a decision answered: the message it quotes, or the
    /// latest card a member asked before it in the loaded 话题.
    fn decision_question(&self, decision: &Message) -> Option<String> {
        if let Some(q) = &decision.quote_of {
            return Some(q.clone());
        }
        let p = &self.services.provider;
        self.messages
            .iter()
            .rev()
            .skip_while(|m| m.id != decision.id)
            .skip(1)
            .find(|m| {
                m.deleted_at.is_none()
                    && self.v2_member(&m.author_id).is_some_and(Member::is_bot)
                    && (p.card(&m.group_id, &m.id).is_some()
                        || p.card_v2(&m.group_id, &m.id).is_some())
            })
            .map(|m| m.id.clone())
    }

    /// The member of `id` in the open 群.
    fn v2_member(&self, id: &str) -> Option<&Member> {
        self.members_by_id.get(id)
    }

    /// The sender line of a message block (NATIVE.md §9.2): the name in
    /// Headline, then 岗位 and time as one `secondary` Subheadline run
    /// (`前端实习 · 09:12`). No tag pill.
    pub(super) fn v2_meta(
        &self,
        author: Option<&Member>,
        at: crate::data::Millis,
        cx: &App,
    ) -> AnyElement {
        self.v2_meta_with(author, at, false, cx)
    }

    /// The author line (§2.17, §2.21): name 14 medium, role 12 muted, time
    /// 12 muted on one line. The role truncates first, then the name; the
    /// time keeps its own slot. `muted` draws the name of a deleted message
    /// in muted, regular weight (§2.7 tombstone).
    pub(super) fn v2_meta_with(
        &self,
        author: Option<&Member>,
        at: crate::data::Millis,
        muted: bool,
        cx: &App,
    ) -> AnyElement {
        self.v2_meta_clock(author, model::clock(at).into(), muted, cx)
    }

    pub(super) fn v2_meta_clock(
        &self,
        author: Option<&Member>,
        time: gpui::SharedString,
        muted: bool,
        cx: &App,
    ) -> AnyElement {
        let k = native_colors(cx);
        let role = author
            .and_then(|a| a.role.clone())
            .filter(|r| !r.trim().is_empty());
        let name = ui::truncating(
            "sender-name",
            // D1-56: the avatar sits in the gutter; no emoji "avatar" again.
            author
                .map(|m| crate::ui::avatar::name_beside_avatar(&m.name).to_string())
                .unwrap_or_default(),
        )
        .flex_shrink(1.)
        .min_w(px(24.))
        .n_headline()
        .text_color(if muted { k.secondary } else { k.label });
        let name = if muted {
            name.font_weight(gpui::FontWeight::NORMAL)
        } else {
            name
        };
        div()
            .h(px(18.))
            .min_w_0()
            .flex()
            .items_baseline()
            .gap(space::S6)
            .child(name)
            .children(role.map(|role| {
                crate::ui::truncate::TruncText::new(role.trim().to_string())
                    .id("sender-role")
                    .flex_shrink(1000.)
                    .min_w(px(0.))
                    .n_subheadline()
                    .text_color(k.secondary)
            }))
            .child(
                div()
                    .flex_none()
                    .n_subheadline()
                    .n_figures()
                    .text_color(k.secondary)
                    .child(time),
            )
            .into_any_element()
    }

    /// Cached lookup of what replaces `message` in the v2 style (`find.rs`),
    /// falling back to computing it when outside `row_meta_cache`.
    pub(super) fn v2_special(&self, message: &Message) -> Option<Special> {
        if self.v2
            && !message.streaming
            && let Some(meta) = self.row_meta_cache.get(model::key(message))
            && meta.v2_stamp == self.v2_stamp
            && meta.created_at == message.created_at
            && meta.edited_at == message.edited_at
            && meta.deleted_at == message.deleted_at
            && meta.body_len == message.body.len()
            && meta.id_non_empty == !message.id.is_empty()
        {
            return meta.v2_special.clone();
        }
        let decisions = self
            .services
            .provider
            .topic_decisions(&message.group_id, &message.topic_id);
        self.compute_v2_special(message, &decisions)
    }

    /// What replaces `message` in the v2 style, computed once per refresh
    /// using the topic's pre-fetched `decisions`.
    pub(super) fn compute_v2_special(
        &self,
        message: &Message,
        decisions: &[crate::data::v2::Decision],
    ) -> Option<Special> {
        if message.deleted_at.is_some() || message.id.is_empty() {
            return None;
        }
        let author = self.v2_member(&message.author_id);
        let bot = author.is_some_and(Member::is_bot);
        let has_card = self
            .services
            .provider
            .card(&message.group_id, &message.id)
            .is_some();
        if has_card {
            return None;
        }
        if bot && let Some(to) = routed_to(message, &self.members) {
            return Some(Special::Routed(to.name.clone()));
        }
        if !bot
            && let Some(d) = decisions
                .iter()
                .find(|d| d.by == message.author_id && (d.at - message.created_at).abs() < 60_000)
        {
            return Some(Special::Decision(d.text.clone()));
        }
        if bot && let Some((title, rest)) = result_parts(&message.body) {
            let proof = self
                .services
                .provider
                .message_proof(&message.group_id, &message.id);
            let finished_run = self.runs.iter().any(|r| {
                r.bot_id == message.author_id
                    && r.status == RunStatus::Done
                    && r.ended_at
                        .is_some_and(|end| (end - message.created_at).abs() <= 10 * 60_000)
            });
            if !proof.is_empty() || finished_run {
                return Some(Special::Done { title, rest, proof });
            }
        }
        None
    }

    /// Renders a precomputed `Special` row in the v2 style, and whether a
    /// double-click anywhere on it replies (the 转给 line; the done card takes
    /// it in its text column, 选了 has a click of its own).
    pub(super) fn v2_special_row_from(
        &mut self,
        message: &Message,
        key: &str,
        clock: gpui::SharedString,
        special: Special,
        cx: &mut Context<Self>,
    ) -> (AnyElement, bool) {
        let author = self.v2_member(&message.author_id).cloned();
        match special {
            Special::Routed(to) => (self.v2_routing_row(author.as_ref(), &to, clock, cx), true),
            Special::Decision(text) => (
                self.v2_decision_row(message, author.as_ref(), &text, clock, cx),
                false,
            ),
            Special::Done { title, rest, proof } => (
                self.v2_done_card(message, key, author.as_ref(), clock, title, rest, proof, cx),
                false,
            ),
        }
    }

    /// A quiet one-line system row (NATIVE.md §9.2: 转给, 选了): Callout
    /// `secondary` text in the text column, the time after it in `tertiary`.
    fn system_row(
        lead: Option<AnyElement>,
        text: String,
        clock: gpui::SharedString,
        cx: &App,
    ) -> gpui::Div {
        let k = native_colors(cx);
        div()
            .pl(GUTTER + space::S12)
            .min_h(px(20.))
            .flex()
            .items_center()
            .gap(space::S6)
            .n_callout()
            .text_color(k.secondary)
            .children(lead)
            .child(div().min_w_0().flex_shrink(1.).one_line().child(text))
            .child(
                div()
                    .flex_none()
                    .n_figures()
                    .text_color(k.tertiary)
                    .child(clock),
            )
    }

    fn v2_routing_row(
        &self,
        author: Option<&Member>,
        to: &str,
        clock: gpui::SharedString,
        cx: &App,
    ) -> AnyElement {
        let text = fill(
            c::ROUTED,
            &[
                ("from", &author.map(|a| a.name.clone()).unwrap_or_default()),
                ("to", to),
            ],
        );
        div()
            .px(space::S8)
            .child(Self::system_row(None, text, clock, cx))
            .into_any_element()
    }

    fn v2_decision_row(
        &self,
        message: &Message,
        author: Option<&Member>,
        text: &str,
        clock: gpui::SharedString,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let name = author.map(|a| a.name.clone()).unwrap_or_default();
        let line = format!("{name} {}", fill(c::PICKED, &[("text", text)]));
        // The check draws once, when the answer is new; a record read later
        // shows it whole. Rows show `checkmark` in `secondary` (§6).
        let mark = div()
            .flex_none()
            .size(px(14.))
            .child(ui::motion::check_mark(
                ElementId::Name(format!("v2-dec-check-{}", message.id).into()),
                ui::sym(Sym::Check, ui::SymSize::INLINE_SMALL, k.secondary).into_any_element(),
                px(14.),
                ui::motion::just_answered(message.created_at),
                cx,
            ))
            .into_any_element();
        let see = self.decision_question(message);
        div()
            .id(ElementId::Name(
                format!("v2-decision-{}", message.id).into(),
            ))
            .px(space::S8)
            .child(Self::system_row(Some(mark), line, clock, cx))
            .when_some(see, |el, q| {
                el.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(c::SEE_QUESTION).build(window, cx)
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.show_message(&q, cx);
                }))
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn v2_done_card(
        &mut self,
        message: &Message,
        key: &str,
        author: Option<&Member>,
        clock: gpui::SharedString,
        title: String,
        rest: String,
        mut proof: Vec<Proof>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.services.provider.clone();
        let changes = p.topic_changes(&message.group_id, &message.topic_id);
        // Derive what the provider did not report: the change of the 话题
        // and the 产出 the message points to.
        if !proof.iter().any(|x| matches!(x, Proof::Pr { .. }))
            && let Some(ch) = &changes
        {
            proof.insert(
                0,
                Proof::Pr {
                    number: ch.number,
                    additions: ch.additions,
                    deletions: ch.deletions,
                },
            );
        }
        let topic_artifacts = (!message.artifact_refs.is_empty()
            || proof.iter().any(|x| matches!(x, Proof::Artifact { .. })))
        .then(|| p.artifacts(&message.group_id, &message.topic_id));
        for r in &message.artifact_refs {
            if !proof
                .iter()
                .any(|x| matches!(x, Proof::Artifact { artifact_id, .. } if *artifact_id == r.artifact_id))
            {
                let title = topic_artifacts
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find(|a| a.id == r.artifact_id)
                    .map(|a| a.title.clone())
                    .unwrap_or_default();
                proof.push(Proof::Artifact {
                    artifact_id: r.artifact_id.clone(),
                    title,
                    version: r.version,
                });
            }
        }
        let n = native_colors(cx);
        // Facts (NATIVE.md §9.2): symbol + text runs 12 pt apart, no chips.
        let fact = |glyph: AnyElement| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(space::S4)
                .n_callout()
                .n_figures()
                .text_color(n.secondary)
                .child(glyph)
        };
        let small = |sym: Sym, color: Hsla| {
            ui::sym(sym, ui::SymSize::INLINE_SMALL, color).into_any_element()
        };
        let facts: Vec<AnyElement> = proof
            .iter()
            .filter_map(|x| match x {
                Proof::Pr {
                    number,
                    additions,
                    deletions,
                } => Some(
                    fact(small(Sym::Branch, n.secondary))
                        .child(format!("#{number}"))
                        .child(format!("+{additions}"))
                        .child(format!("−{deletions}"))
                        .into_any_element(),
                ),
                Proof::Tests { passed, failed } => Some(
                    fact(if *failed == 0 {
                        small(Sym::Done, n.green)
                    } else {
                        small(Sym::Problem, n.red)
                    })
                    .child(if *failed == 0 {
                        fill(c::TESTS_PASSED, &[("n", &passed.to_string())])
                    } else {
                        fill(c::TESTS_FAILED, &[("failed", &failed.to_string())])
                    })
                    .into_any_element(),
                ),
                Proof::Recording { duration_ms } => Some(
                    fact(small(Sym::Play, n.secondary))
                        .child(fill(c::RECORDING, &[("time", &media_time(*duration_ms))]))
                        .into_any_element(),
                ),
                Proof::Checks { passed, total } => Some(
                    fact(small(Sym::Done, n.green))
                        .child(fill(
                            c::CHECKS_CHIP,
                            &[
                                ("passed", &passed.to_string()),
                                ("total", &total.to_string()),
                            ],
                        ))
                        .into_any_element(),
                ),
                Proof::Artifact { .. } => None,
            })
            .collect();

        let mut links: Vec<AnyElement> = Vec::new();
        if let Some(ch) = changes.filter(|_| proof.iter().any(|x| matches!(x, Proof::Pr { .. }))) {
            let state = match ch.state {
                ChangeState::Open => c::CHANGES_OPEN,
                ChangeState::Merging => c::CHANGES_MERGING,
                ChangeState::Merged => c::CHANGES_MERGED,
                ChangeState::Closed => c::CHANGES_CLOSED,
            };
            let open = cx.listener(|this, _: &ClickEvent, _, cx| {
                this.services
                    .nav
                    .update(cx, |nav, cx| nav.set_right_pane(RightPane::Changes, cx));
            });
            links.push(
                link_row(ElementId::Name(format!("v2-pr-{key}").into()), cx)
                    .child(ui::sym(Sym::PullRequest, ui::SymSize::INLINE, n.secondary))
                    .child(div().flex_none().n_figures().child(format!(
                        "{} #{}",
                        c::PR_LABEL,
                        ch.number
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .one_line()
                            .text_color(n.secondary)
                            .child(ch.title.clone()),
                    )
                    .when(ch.checks_total > 0, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .n_subheadline()
                                .text_color(n.secondary)
                                .child(fill(
                                    c::PR_ROW_META,
                                    &[("n", &ch.checks_passed.to_string()), ("state", state)],
                                )),
                        )
                    })
                    .child(open_arrow(
                        ElementId::Name(format!("v2-pr-open-{key}").into()),
                        c::OPEN_CHANGES,
                        cx,
                    ))
                    .on_click(open)
                    .into_any_element(),
            );
        }
        for x in &proof {
            let Proof::Artifact {
                artifact_id,
                title,
                version,
            } = x
            else {
                continue;
            };
            let listed = topic_artifacts
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|a| a.id == *artifact_id);
            let in_pane = crate::views::artifacts::host::version_in_pane(
                artifact_id,
                Some(*version),
                listed.as_ref().map_or(*version, |a| a.version),
                cx,
            );
            let glyph = listed.as_ref().map_or(Sym::Document, |a| {
                crate::views::artifact_page::list::ListKind::of(p.as_ref(), a).sym()
            });
            let kind = listed.map(|a| kind_text(a.kind)).unwrap_or(c::KIND_PAGE);
            let pane = RightPane::Artifact {
                id: artifact_id.clone(),
                version: Some(*version),
            };
            links.push(
                link_row(
                    ElementId::Name(format!("v2-out-{key}-{artifact_id}").into()),
                    cx,
                )
                .child(ui::sym(glyph, ui::SymSize::INLINE, n.secondary))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink(1.)
                        .one_line()
                        .child(fill(c::OUTPUT_ROW, &[("title", title)])),
                )
                .child(
                    div()
                        .flex_none()
                        .n_subheadline()
                        .n_figures()
                        .text_color(n.secondary)
                        .child(fill(
                            c::OUTPUT_META,
                            &[("v", &version.to_string()), ("kind", kind)],
                        )),
                )
                .child(div().flex_1())
                .child(if in_pane {
                    crate::views::artifacts::host::in_pane_label(cx).into_any_element()
                } else {
                    open_arrow(
                        ElementId::Name(format!("v2-out-open-{key}-{artifact_id}").into()),
                        c::OPEN_OUTPUT,
                        cx,
                    )
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let pane = pane.clone();
                    this.services
                        .nav
                        .update(cx, |nav, cx| nav.set_right_pane(pane, cx));
                }))
                .into_any_element(),
            );
        }

        let body = (!rest.is_empty()).then(|| {
            let slot = format!("done:{key}");
            let targets = self.mention_targets.clone();
            markdown::message_body_stateful(rest, &targets, false, None, None, |source| {
                self.body_state_for(&slot, key, source, cx)
            })
            .0
            .w_full()
            .text_color(n.label)
        });
        // §2.4 card header slot: the StatusBadge before the title, in the
        // §2.12 word: a run result is 已交付 (D17, review 5 X-03); 完成 is a
        // done 话题.
        let state = div().flex().child(crate::ui::native::StatusBadge::new(
            crate::ui::native::BadgeState::Done,
            crate::copy::common::STATUS_DELIVERED,
        ));
        // §2.4 compact in-thread card on the one card surface (v18: radius
        // 14, the card fill, shadow sm and the 6 % ring, no 1 px border),
        // the one width, p 16. In dark its ring is the border color, as on every other
        // card of the thread.
        let card = crate::ui::native::blocks::panel_card_surface(cx)
            .w_full()
            .max_w(TEXT_MAX)
            .overflow_hidden()
            .p(space::S16)
            .flex()
            .flex_col()
            .child(state)
            .child(
                div()
                    .mt(space::S4)
                    .n_headline()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(n.label)
                    .child(title),
            )
            .children(body.map(|b| div().mt(space::S6).child(b)))
            .when(!facts.is_empty(), |el| {
                el.child(
                    div()
                        .mt(space::S10)
                        .flex()
                        .flex_wrap()
                        .gap_x(space::S12)
                        .gap_y(space::S4)
                        .children(facts),
                )
            })
            .when(!links.is_empty(), |el| {
                el.child(
                    div().mt(space::S10).flex().flex_col().children(
                        links
                            .into_iter()
                            .map(|l| div().border_t(px(1.)).border_color(n.separator).child(l)),
                    ),
                )
            });
        div()
            .px(space::S8)
            .pt(space::S4)
            .pb(space::S4)
            .flex()
            .gap(space::S12)
            // The avatar @s its member like on every message row.
            .child(self.avatar_hit(
                author,
                key,
                GUTTER,
                ui::MemberAvatar::new(author, GUTTER),
                cx,
            ))
            .child({
                let text = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(space::S6)
                    .child(self.v2_meta_clock(author, clock, false, cx))
                    .child(card);
                self.quote_on_double_click(text, key, cx)
            })
            .into_any_element()
    }

    /// The v2 file cards of a message whose files are not images: a 72x44
    /// thumbnail (a dark screen with a play mark for a video), the name and
    /// the mono length and size.
    pub(super) fn v2_files(
        &self,
        message: &Message,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if message.attachments.is_empty()
            || message
                .attachments
                .iter()
                .any(|f| f.is_image() || !f.is_uploaded())
        {
            return None;
        }
        let n = native_colors(cx);
        let p = self.services.provider.clone();
        // A file the app can show (a table, a document, code, a PDF, a video,
        // audio) gets the viewer a 产出 of its kind gets (`files::extra`).
        let mut previews: Vec<Option<AnyElement>> = message
            .attachments
            .iter()
            .enumerate()
            .map(|(i, file)| {
                crate::views::files::extra::inline_viewer(
                    message,
                    file,
                    &p,
                    format!("v2-file-media-{}-{i}", message.id),
                    window,
                    cx,
                )
            })
            .collect();
        Some(
            div()
                .mt(space::S6)
                .flex()
                .flex_col()
                .gap(space::S8)
                .children(message.attachments.iter().enumerate().map(|(i, file)| {
                    if let Some(preview) = previews[i].take() {
                        return preview;
                    }
                    let video = file.mime.starts_with("video/") || file.mime.starts_with("audio/");
                    // T-20, §2.17: one meta recipe for every file item,
                    // `<kind> · <size>` (a transfer adds its state).
                    let kind = crate::views::files::extra::kind_word(file);
                    let meta = match p.media_duration(file) {
                        Some(ms) => {
                            format!("{kind} · {} · {}", media_time(ms), size_text(file.size))
                        }
                        None => format!("{kind} · {}", size_text(file.size)),
                    };
                    // R2-10: the one file item (`files::extra`): the 32
                    // media box, a play symbol for video and audio; a video
                    // with a poster (the sender's, else made here) shows it.
                    let poster = file
                        .mime
                        .starts_with("video/")
                        .then(|| p.file_poster(&message.group_id, &message.topic_id, file))
                        .flatten();
                    let thumb = crate::views::files::extra::file_media_poster(
                        if video { Sym::Play } else { Sym::File },
                        poster,
                        cx,
                    );
                    let file_c: FileAttachment = file.clone();
                    let (g, t) = (message.group_id.clone(), message.topic_id.clone());
                    let name: SharedString = file.name.clone().into();
                    div()
                        .id(ElementId::Name(
                            format!("v2-file-{}-{i}", message.id).into(),
                        ))
                        // §2.4: every attachment item has the one in-thread
                        // width and a 1 px border.
                        .w_full()
                        .max_w(TEXT_MAX)
                        .h(crate::views::files::FILE_ROW_H)
                        .px(space::S12)
                        .rounded(crate::ui::native::tokens::radius::CONTAINER)
                        .border_1()
                        .border_color(n.separator)
                        .bg(n.content)
                        .flex()
                        .items_center()
                        .gap(space::S12)
                        .child(thumb)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                // F3: cut in the middle, so the extension
                                // stays; the whole name in the tooltip.
                                .child(
                                    crate::ui::truncate::file_name(name)
                                        .id(SharedString::from(format!(
                                            "v2-file-name-{}-{i}",
                                            message.id
                                        )))
                                        .n_headline()
                                        .text_color(n.label),
                                )
                                .child(
                                    div()
                                        .n_subheadline()
                                        .n_figures()
                                        .text_color(n.secondary)
                                        .child(meta),
                                ),
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            open_file(
                                &this.services.provider,
                                &g,
                                &t,
                                &file_c,
                                OpenAction::Open,
                                cx,
                            );
                        }))
                        .into_any_element()
                }))
                .into_any_element(),
        )
    }
}

/// A 32 pt link row inside a done card: Body text, no hover fill.
fn link_row(id: ElementId, cx: &App) -> gpui::Stateful<gpui::Div> {
    let k = native_colors(cx);
    div()
        .id(id)
        .w_full()
        .h(px(32.))
        .flex()
        .items_center()
        .gap(space::S8)
        .n_body()
        .text_color(k.label)
}

/// The trailing `arrow.up.forward` borderless button of a row that opens
/// something in the right pane (NATIVE.md §9.3: no text links).
fn open_arrow(id: ElementId, name: &'static str, cx: &App) -> AnyElement {
    let k = native_colors(cx);
    div()
        .id(id)
        .flex_none()
        .size(px(24.))
        .mr(px(-6.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(k.fill_hover))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(name).build(window, cx))
        .child(ui::sym(Sym::OpenExternal, ui::SymSize::INLINE, k.secondary))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bold_first_line_is_the_result_title() {
        assert_eq!(
            result_parts("**改好了：不再重复**\n\n原因是…"),
            Some(("改好了：不再重复".into(), "原因是…".into()))
        );
        assert_eq!(result_parts("收到，先复现。"), None);
        assert_eq!(result_parts("**半截"), None);
    }

    #[gpui::test]
    fn core_provider_v2_topic_page_scrolls_and_hovers_cleanly(cx: &mut gpui::TestAppContext) {
        use chat_core::proto::{Event, EventData, MessageCreatedData};
        use gpui::{AppContext as _, VisualTestContext};

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::app::bind_view_keys(cx);
            crate::views::settings::prefs::stop_saving();
        });
        let root = std::env::temp_dir().join(format!("v2-scroll-test-{}", std::process::id()));
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let core = crate::provider::seeded::seeded(&root, now);
        // Append 120 realistic Markdown messages (tables, code fences, mentions, bold results)
        // directly into the SQLite store of the seeded `CoreProvider`.
        let client = core.client().expect("seeded client");
        let mut events = Vec::with_capacity(120);
        for i in 0..120u64 {
            let seq = 16 + i;
            let author = if i % 3 == 0 {
                crate::provider::seeded::ME
            } else {
                crate::provider::seeded::FORGE
            };
            let body = match i % 4 {
                0 => format!("@Joye 第 {i} 轮检查结果：**通过**，继续观察滚动帧耗时。"),
                1 => format!(
                    "| 指标 | 轮次 {i} | 状态 |\n| - | -: | - |\n| p95 | 4.2ms | 正常 |\n| SQLite | 0 | 命中 |"
                ),
                2 => format!("```rust\nfn step_{i}() -> usize {{ {i} }}\n```"),
                _ => format!("**阶段汇报 {i}**\n\n已完成缓存校验。"),
            };
            let msg: chat_core::proto::Message = serde_json::from_value(serde_json::json!({
                "id": format!("01SEEDPERF{i:04}"),
                "clientMsgId": format!("c-perf-{i}"),
                "groupId": crate::provider::seeded::GROUP,
                "topicId": crate::provider::seeded::TOPIC,
                "authorId": author,
                "body": body,
                "mentions": [],
                "createdSeq": seq,
                "createdAt": now + i * 1_000,
            }))
            .unwrap();
            events.push(Event {
                seq,
                group_id: crate::provider::seeded::GROUP.into(),
                at: now + i * 1_000,
                actor_id: author.into(),
                data: EventData::MessageCreated(Box::new(MessageCreatedData { message: msg })),
            });
        }
        client
            .store()
            .apply_events(crate::provider::seeded::GROUP, &events)
            .expect("bulk events");

        let tl_slot = std::rc::Rc::new(std::cell::RefCell::new(None));
        let keep = tl_slot.clone();
        let provider: std::sync::Arc<dyn crate::data::ChatProvider> = core.clone();
        let window = cx
            .update(|cx| {
                let services = crate::app::Services::new(provider, cx);
                services.nav.update(cx, |nav, cx| {
                    nav.open_topic(
                        crate::provider::seeded::GROUP.into(),
                        crate::provider::seeded::TOPIC.into(),
                        cx,
                    )
                });
                cx.open_window(Default::default(), move |window, cx| {
                    let timeline = cx.new(|cx| TimelineView::new(services.clone(), cx));
                    let composer = cx.new(|cx| {
                        crate::views::composer::ComposerView::new(services.clone(), window, cx)
                    });
                    *keep.borrow_mut() = Some(timeline.clone());
                    let page = cx.new(|cx| {
                        crate::views::topic_page::TopicPage::new(services, timeline, composer, cx)
                    });
                    cx.new(|cx| gpui_base::Root::new(page, window, cx))
                })
            })
            .expect("window opens");

        let vcx = &mut VisualTestContext::from_window(window.into(), cx);
        vcx.run_until_parked();
        let timeline = tl_slot.borrow().clone().expect("timeline");
        let count = timeline.read_with(vcx, |t, _| t.message_count());
        assert!(count >= 100, "loaded messages in v2 window: {count}");

        // Capture retained `TextViewState` entity id of a tail row before scrolling away.
        let tail_state_before =
            timeline.read_with(vcx, |t, _| t.body_states.entity_id("c-perf-118"));
        assert!(
            tail_state_before.is_some(),
            "tail message body has a retained TextViewState"
        );

        // Scroll up through the messages (including growing the window) and back down.
        for _ in 0..8 {
            vcx.update(|_, cx| {
                timeline.update(cx, |t, cx| t.selftest_scroll_up(px(480.), cx));
            });
            vcx.run_until_parked();
        }
        let grown = timeline.read_with(vcx, |t, _| t.message_count());
        assert!(grown > 100, "scrolling up grew the window: {grown}");

        for _ in 0..8 {
            vcx.update(|_, cx| {
                timeline.update(cx, |t, cx| t.selftest_scroll_up(px(-480.), cx));
            });
            vcx.run_until_parked();
        }
        let tail_state_after =
            timeline.read_with(vcx, |t, _| t.body_states.entity_id("c-perf-118"));
        assert_eq!(
            tail_state_before, tail_state_after,
            "scrolling offscreen and back reuses the exact TextViewState entity"
        );

        // Live edit of a bot message into a routed `@Joye` line updates `row_meta.v2_special`
        // immediately without leaving stale `row_meta_cache` state.
        let routed_edit = Event {
            seq: 136,
            group_id: crate::provider::seeded::GROUP.into(),
            at: now + 125_000,
            actor_id: crate::provider::seeded::FORGE.into(),
            data: EventData::MessageUpdated(chat_core::proto::MessageUpdatedData {
                message_id: "01SEEDPERF0118".into(),
                body: "转给 @Joye。".into(),
                edited_at: now + 125_000,
                streaming: false,
                ..Default::default()
            }),
        };
        client
            .store()
            .apply_events(crate::provider::seeded::GROUP, &[routed_edit])
            .expect("edit event");
        vcx.update(|_, cx| {
            timeline.update(cx, |t, cx| {
                t.refresh(cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        timeline.read_with(vcx, |t, _| {
            let ix = t
                .messages
                .iter()
                .position(|m| m.id == "01SEEDPERF0118")
                .expect("edited row present");
            assert!(
                matches!(t.row_meta[ix].v2_special, Some(Special::Routed(_))),
                "live edit updated row_meta.v2_special: {:?}",
                t.row_meta[ix].v2_special
            );
            assert_eq!(t.v2_special(&t.messages[ix]), t.row_meta[ix].v2_special);
        });

        // A bot result message posted while its run is still Running starts with `v2_special = None`,
        // then promotes to `Some(Special::Done { .. })` when `RunEnded` lands without editing the body.
        let result_at = now + 130_000;
        let run_id = "run-promote-done";
        let result_msg_id = "01SEEDRUNRES";
        let mut result_msg = chat_core::proto::Message {
            id: result_msg_id.into(),
            client_msg_id: "c-run-res".into(),
            group_id: crate::provider::seeded::GROUP.into(),
            topic_id: crate::provider::seeded::TOPIC.into(),
            author_id: crate::provider::seeded::FORGE.into(),
            body: "**完成优化**\n滚动与缓存验证全部通过。".into(),
            mentions: Vec::new(),
            created_seq: 137,
            created_at: result_at,
            ..Default::default()
        };
        result_msg.created_at = result_at;
        let run_running: chat_core::proto::BotRun = serde_json::from_value(serde_json::json!({
            "id": run_id,
            "botId": crate::provider::seeded::FORGE,
            "groupId": crate::provider::seeded::GROUP,
            "topicId": crate::provider::seeded::TOPIC,
            "status": "running",
            "createdAt": result_at,
            "updatedAt": result_at
        }))
        .expect("running BotRun");
        client
            .store()
            .apply_events(
                crate::provider::seeded::GROUP,
                &[
                    Event {
                        seq: 137,
                        group_id: crate::provider::seeded::GROUP.into(),
                        at: result_at,
                        actor_id: crate::provider::seeded::FORGE.into(),
                        data: EventData::MessageCreated(Box::new(
                            chat_core::proto::MessageCreatedData {
                                message: result_msg,
                            },
                        )),
                    },
                    Event {
                        seq: 138,
                        group_id: crate::provider::seeded::GROUP.into(),
                        at: result_at,
                        actor_id: crate::provider::seeded::FORGE.into(),
                        data: EventData::RunUpdated(chat_core::proto::RunUpdatedData {
                            run: run_running,
                        }),
                    },
                ],
            )
            .expect("running result events");
        vcx.update(|_, cx| {
            timeline.update(cx, |t, cx| {
                t.refresh(cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        timeline.read_with(vcx, |t, _| {
            let ix = t
                .messages
                .iter()
                .position(|m| m.id == result_msg_id)
                .expect("result message present");
            assert!(
                t.row_meta[ix].v2_special.is_none(),
                "still running: {:?}",
                t.row_meta[ix].v2_special
            );
        });
        let run_done: chat_core::proto::BotRun = serde_json::from_value(serde_json::json!({
            "id": run_id,
            "botId": crate::provider::seeded::FORGE,
            "groupId": crate::provider::seeded::GROUP,
            "topicId": crate::provider::seeded::TOPIC,
            "status": "done",
            "resultMessageId": result_msg_id,
            "createdAt": result_at,
            "updatedAt": result_at + 1000,
            "endedAt": result_at + 1000
        }))
        .expect("done BotRun");
        client
            .store()
            .apply_events(
                crate::provider::seeded::GROUP,
                &[Event {
                    seq: 139,
                    group_id: crate::provider::seeded::GROUP.into(),
                    at: result_at + 1000,
                    actor_id: crate::provider::seeded::FORGE.into(),
                    data: EventData::RunUpdated(chat_core::proto::RunUpdatedData { run: run_done }),
                }],
            )
            .expect("run ended event");
        vcx.update(|_, cx| {
            timeline.update(cx, |t, cx| {
                t.refresh(cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        timeline.read_with(vcx, |t, _| {
            let ix = t
                .messages
                .iter()
                .position(|m| m.id == result_msg_id)
                .expect("result message present");
            assert!(
                matches!(t.row_meta[ix].v2_special, Some(Special::Done { .. })),
                "RunEnded must promote row_meta.v2_special to Done: {:?}",
                t.row_meta[ix].v2_special
            );
            assert_eq!(t.v2_special(&t.messages[ix]), t.row_meta[ix].v2_special);
        });

        core.sign_out_local_for_selftest();
        let _ = std::fs::remove_dir_all(&root);
    }
}
