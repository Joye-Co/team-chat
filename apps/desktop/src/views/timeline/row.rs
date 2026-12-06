//! One timeline row (DESIGN.md §7.5, §8.1): what sits above the message (the
//! topic start block on the first row, a date divider when the day changes,
//! the new-messages divider), then the message: a 36 pt gutter (the avatar,
//! or the hover time of a continuation), the meta line (name, bot role tag,
//! time), the steps row, the body, extras, the send state and the hover
//! toolbar. Consecutive messages of one author within five minutes share one
//! meta line.

use gpui::{
    AnyElement, App, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable as _,
    button::Button,
    input::Textarea,
    menu::{ContextMenuExt as _, DropdownMenu as _},
    popover::Popover,
};

use super::{TimelineView, extras, model};
use crate::ui::NamedButton as _;
use crate::{
    copy::{common, fill, timeline as t},
    data::{Member, Message, SendState, Topic},
    markdown,
    theme::{self, Type as _, space},
    ui::{self, Sym},
};

/// The row's inset inside the content box: hover fills reach 8 pt past the
/// text (§7.5).
const ROW_INSET: Pixels = px(8.);
/// How long after sending I can still 撤回 a message (Feishu's 24 hours).
pub(super) const RECALL_WINDOW_MS: crate::data::Millis = 24 * 60 * 60 * 1000;

impl TimelineView {
    pub(super) fn render_row(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(message) = self.messages.get(ix).cloned() else {
            return div().into_any_element();
        };
        let key = model::key(&message).to_string();
        // --- v11/pb-cards: a drawn row is on screen (a card's jump to its reply) ---
        crate::views::cards::v21::interact::mark_drawn(&message.id, cx);
        // --- end v11/pb-cards ---
        let prev_ix = ix.checked_sub(1);
        let prev = prev_ix.and_then(|i| self.messages.get(i));
        let start = ix == 0 && !self.has_older;
        let cur_day = self
            .row_meta
            .get(ix)
            .map(|m| m.day)
            .unwrap_or_else(|| model::local_day(message.created_at));
        let new_day = !start
            && match prev_ix {
                None => true,
                Some(pi) => {
                    let prev_day = self
                        .row_meta
                        .get(pi)
                        .map(|m| m.day)
                        .unwrap_or_else(|| prev.and_then(|p| model::local_day(p.created_at)));
                    prev_day != cur_day
                }
            };
        let divider = self.divider_key.as_deref() == Some(key.as_str()) && ix > 0;
        // A v2 row that replaces its message (a routing line, a decision
        // record, a result card) has its own header: it never joins a group,
        // and the next message starts a new one.
        let cur_special = self
            .row_meta
            .get(ix)
            .is_some_and(|m| m.v2_special.is_some());
        let prev_special = prev_ix
            .and_then(|pi| self.row_meta.get(pi))
            .is_some_and(|m| m.v2_special.is_some());
        let grouped = !divider
            && !new_day
            && prev.is_some_and(|prev| {
                model::continues_group(prev, &message)
                    && !(self.v2 && (prev_special || cur_special))
            });
        let last = ix + 1 == self.messages.len();

        let v2 = self.v2;
        let has_day_label = v2 && (start || new_day);
        let mut item = div()
            .w_full()
            .when(!v2, |el| el.px(theme::CONTENT_GUTTER - ROW_INSET))
            .flex()
            .flex_col()
            .when(last, |el| el.pb(space::S8))
            // T-01: the sticky date reads where this row and its own date
            // label paint (`TimelineView::date_label_gone`).
            .when(has_day_label, |el| {
                el.relative().child(self.date_mark(&key, false))
            });
        let older_loading = ix == 0 && self.has_older && self.provider_loading;
        if ix == 0 {
            // §2.17: the thread-start block sits 24 under the header.
            item = item.pt(if start || (v2 && older_loading) {
                if v2 { space::S24 } else { space::S16 }
            } else {
                space::S10
            });
        }
        if older_loading {
            // §2.14: 2 message skeleton rows in the flow above the first
            // message; they scroll with it and never clip it.
            item = item.child(
                div()
                    .px(ROW_INSET)
                    .pb(space::S16)
                    .child(ui::native::skeleton_rows(
                        ui::native::SkeletonKind::Message,
                        2,
                    )),
            );
        }
        if v2 {
            // The thread-start block opens a 话题 whose first message is
            // loaded; the date of the first message follows it.
            if start && let Some(topic) = self.topic.clone() {
                item = item.child(self.render_start_v2(&topic, cx));
            }
            if start || new_day {
                let mark = self.date_mark(&key, true).into_any_element();
                let label = self
                    .row_meta
                    .get(ix)
                    .map(|m| m.date_label.clone())
                    .unwrap_or_else(|| super::v2::date_label_for_day(cur_day).into());
                // T-15: the pill stands for this label: keep its place, do
                // not draw it.
                let hidden = self.sticky_row.as_deref() == Some(key.as_str());
                item = item.child(
                    div()
                        .when(hidden, |d| d.opacity(0.))
                        .child(super::v2::date_divider_labeled(label, mark, cx)),
                );
            }
        } else {
            if start && let Some(topic) = self.topic.clone() {
                item = item.child(self.render_start(&topic, cx));
            }
            if new_day {
                item = item.child(date_divider(message.created_at, cx));
            }
        }
        if self.divider_key.as_deref() == Some(key.as_str()) {
            // The first unread row is drawn, so it is on screen (the jump
            // pill must not show), also when it is the first row and has no
            // divider line.
            self.divider_painted = true;
        }
        if divider {
            item = item.child(if v2 {
                super::v2::rule_divider(t::NEW_MESSAGES, false, cx)
            } else {
                new_messages_divider(cx).into_any_element()
            });
        }
        let gap = if grouped {
            None
        } else if start && !v2 {
            Some(space::S12)
        } else {
            Some(space::S6)
        };
        let mut message_row = self.render_message(ix, &message, &key, grouped, window, cx);
        if self
            .arrived
            .get(&key)
            .is_some_and(|at| at.elapsed() < theme::motion::SLOW)
        {
            // A message that arrives while the 话题 is open rises in once
            // (200 ms, out curve); with Reduce motion it only fades (§12).
            message_row = ui::motion::arrive(
                ElementId::Name(format!("arrive-{key}").into()),
                div().child(message_row),
                cx,
            );
        }
        // The plan cards of the members at work follow the last message, in
        // the list so they scroll with the 话题 (Live.dc.html).
        let plans = if v2 && last {
            self.render_plans(cx)
        } else {
            Vec::new()
        };
        let item = item
            .children(gap.map(|h| div().flex_none().h(h)))
            .child(message_row)
            .children(plans);
        if v2 {
            // Opening a 话题 paints its rows at rest (§12: switching topics
            // is never animated); only a message that arrives rises in.
            let item: AnyElement = item.into_any_element();
            // NATIVE.md §9.2: the transcript takes the full content width;
            // avatars start on the shared leading inset, the trailing inset
            // is 24 pt; message text stops at 680 pt.
            return div()
                .w_full()
                .pl(super::v2::LEADING - ROW_INSET)
                .pr(super::v2::SIDE - ROW_INSET)
                .child(item)
                .into_any_element();
        }
        item.into_any_element()
    }

    fn render_message(
        &mut self,
        ix: usize,
        message: &Message,
        key: &str,
        grouped: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_clock = self
            .row_meta
            .get(ix)
            .map(|m| m.clock.clone())
            .unwrap_or_else(|| model::clock(message.created_at).into());
        if self.v2
            && self.editing.as_ref().is_none_or(|e| e.key != key)
            && let Some(special) = self.row_meta.get(ix).and_then(|m| m.v2_special.clone())
        {
            let (row, row_quotes) = self.v2_special_row_from(message, key, row_clock, special, cx);
            // v12/behavior: the special rows get the message menu too (§7.3),
            // and the hover band and toolbar of a message row, so 回复 is
            // where it is on every other message. A double-click replies: on
            // the whole 转给 line, in the done card's text column (its avatar
            // @s); not on 选了, whose own click shows the question.
            let menu_key: SharedString = key.to_string().into();
            let view = cx.entity().downgrade();
            let hovered =
                self.hovered.as_deref() == Some(key) || self.menu_open.as_deref() == Some(key);
            let picking = self
                .reacting
                .as_ref()
                .is_some_and(|(k, from_pill)| k == key && !from_pill);
            let toolbar = (hovered || picking).then(|| self.render_hover_toolbar(message, key, cx));
            let hover_key = menu_key.clone();
            let quote_key = menu_key.clone();
            let selector = format!("special-{key}");
            return div()
                .id(ElementId::Name(format!("special-{key}").into()))
                .debug_selector(move || selector)
                .relative()
                .w_full()
                .rounded(theme::radius::MD)
                .when(hovered || picking, |el| {
                    el.bg(crate::ui::native::native_colors(cx).fill.opacity(0.5))
                })
                .on_hover(Self::track_hover(hover_key, cx))
                .when(row_quotes, |el| {
                    self.quote_on_double_click(el, &quote_key, cx)
                })
                .child(row)
                .children(toolbar)
                .context_menu(move |menu, _, cx| {
                    super::menu::build_for_key(menu, view.clone(), &menu_key, false, cx)
                })
                .into_any_element();
        }
        let v2 = self.v2;
        let colors = theme::colors(cx);
        let author = self.members_by_id.get(&message.author_id).cloned();
        let starts_rtl = self
            .row_meta
            .get(ix)
            .map(|m| m.starts_rtl)
            .unwrap_or_else(|| crate::markdown::starts_rtl(&message.body));
        let deleted = message.deleted_at.is_some();
        // A row whose 更多 menu is open keeps its hover look and toolbar.
        let hovered =
            self.hovered.as_deref() == Some(key) || self.menu_open.as_deref() == Some(key);
        let editing = self
            .editing
            .as_ref()
            .filter(|e| e.key == key)
            .map(|e| e.input.clone());

        let message_refs = if deleted {
            Vec::new()
        } else {
            self.services.provider.message_block_refs(message)
        };
        let ctx = extras::ExtrasContext {
            provider: &self.services.provider,
            members: &self.members,
            members_by_id: Some(&self.members_by_id),
            mention_targets: Some(&self.mention_targets),
            window_messages: &self.messages,
            me: self.me.as_deref(),
            block_refs: Some(&message_refs),
        };
        let above = extras::render(extras::Placement::AboveBody, message, &ctx, window, cx);
        let v2_files = if v2 {
            self.v2_files(message, window, cx)
        } else {
            None
        };
        let below = if v2_files.is_some() {
            let mut out = vec![];
            out.extend(v2_files);
            out.extend(extras::render_without_files(
                extras::Placement::BelowBody,
                message,
                &ctx,
                window,
                cx,
            ));
            out
        } else {
            extras::render(extras::Placement::BelowBody, message, &ctx, window, cx)
        };
        let body_hidden = !below.is_empty() && extras::hides_body(message, &ctx);
        if !below.is_empty() && !message.id.is_empty() {
            if self
                .services
                .provider
                .card(&message.group_id, &message.id)
                .is_some()
            {
                self.card_seen = true;
            }
            // The card is drawn as a card (a special row such as a result
            // record draws no actions): the pinned banner may give way to it.
            if self.card_seen_v2(message) || self.card_seen_v1(message) {
                self.cards_drawn.insert(message.id.clone());
            }
        }

        let steps = (!v2 && !deleted && author.as_ref().is_some_and(Member::is_bot))
            .then(|| self.render_steps(message, cx))
            .flatten();

        // inc-refs: the body without the quote lines of its references (drawn as chips).
        let shown_body =
            crate::views::refs::chips::shown_body_with_refs(&message.body, &message_refs);
        let edited = message.edited_at.is_some() && !deleted;
        // ⌘F: the find marks of this row, and a band when the current match
        // cannot be marked in the text (code, a link, a jumbo emoji).
        let find_marks = (!deleted)
            .then(|| self.find_marked_body(key, shown_body, cx))
            .flatten();
        let find_band = find_marks
            .as_ref()
            .is_some_and(|(_, _, unmarked)| *unmarked)
            || (model::is_jumbo(shown_body) && self.is_find_current_row(key));
        // The mark follows the last line (§7.5, U12): inside the body text
        // when it can, on its own line only after a code block or a table.
        let mut mark_inline = false;
        let body: Option<AnyElement> = if deleted {
            // A recalled message (§2.7 tombstone): a 16 muted icon and 14
            // muted text. The icon is the recall arrow, not a trash can.
            // Mine, recalled in this run: 重新编辑 puts the text back in the
            // composer.
            let reedit = self.can_reedit(message).then(|| {
                let m = message.clone();
                ui::native::push_button(
                    ElementId::Name(format!("reedit-{key}").into()),
                    t::REEDIT,
                    ui::native::PushStyle::Link,
                    ui::native::PushSize::Small,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.reedit(&m, cx)))
            });
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .t_body()
                    .text_color(colors.text_3)
                    .child(ui::icons::icon(
                        Sym::Undo,
                        ui::native::tokens::icon::MD,
                        colors.text_3,
                    ))
                    .child(t::RECALLED)
                    .children(reedit)
                    .into_any_element(),
            )
        } else if let Some(input) = editing {
            Some(self.render_editor(&input, window, cx))
        } else if body_hidden {
            None
        } else if shown_body.is_empty() && message.streaming {
            Some(
                div()
                    .t_body()
                    .text_color(colors.text_3)
                    .child(t::STREAMING)
                    .into_any_element(),
            )
        } else if shown_body.is_empty() {
            None
        } else if model::is_jumbo(shown_body) {
            // The edited mark sits right of the emoji, on its baseline.
            mark_inline = true;
            Some(
                div()
                    .flex()
                    .items_baseline()
                    .child(
                        div()
                            .type_role(theme::type_scale::EMOJI)
                            .child(shown_body.trim().to_string()),
                    )
                    .when(edited, |el| {
                        el.child(
                            div()
                                .ml(space::S4)
                                .t_meta()
                                .text_color(colors.text_3)
                                .child(t::EDITED),
                        )
                    })
                    .into_any_element(),
            )
        } else {
            // inc-refs: tables and code fences of a sent message can be referenced.
            let refs_body = (!message.id.is_empty() && !message.streaming).then(|| {
                crate::views::refs::markdown::RefsBody {
                    group_id: message.group_id.clone(),
                    topic_id: message.topic_id.clone(),
                    message_id: message.id.clone(),
                    author: author.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
                    block_offset: usize::from(shown_body.len() != message.body.len()),
                }
            });
            // The message a search opened at: its matched words in bold
            // and underlined while the search bar shows (§2.17).
            // A long finished answer of an AI member shows its first blocks and a
            // 展开全文 row. It is decided from the text, before layout; my own
            // messages, a streaming body and a row a search, a reference jump or
            // ⌘F points into are never folded.
            let fold_at = (!message.streaming
                && author.as_ref().is_some_and(Member::is_bot)
                && self.me.as_deref() != Some(message.author_id.as_str()))
            .then(|| markdown::fold::body_fold_at(shown_body))
            .flatten();
            let search_query = self.search_query_for(&message.id);
            let pointed_at =
                search_query.is_some() || find_marks.is_some() || self.highlight_alpha(key) > 0.;
            // What was pointed at stays readable after the highlight fades: this row's
            // long code fences stay open (and only this row's).
            if pointed_at {
                if self.code_open.insert(key.to_string(), true) != Some(true) {
                    markdown::fold::reopen_code(shown_body);
                }
            } else if let Some(now) = self.code_open.get_mut(key) {
                *now = false;
            }
            if fold_at.is_some() && !self.unfolded.contains(key) && pointed_at {
                self.unfolded.insert(key.to_string());
            }
            let folded = fold_at.filter(|_| !self.unfolded.contains(key));
            let find_code = find_marks
                .as_ref()
                .map(|(_, code, _)| code.clone())
                .unwrap_or_default();
            let body_source: SharedString = match (search_query, find_marks, folded) {
                (Some(query), _, _) => markdown::mark_query(shown_body, &query).into(),
                (None, Some((marked, _, _)), _) => marked.into(),
                (None, None, Some(at)) => shown_body[..at].to_string().into(),
                (None, None, None) => shown_body.to_string().into(),
            };
            let fold_row = fold_at.map(|at| {
                let label = match folded {
                    Some(_) => crate::copy::fill(
                        t::BODY_EXPAND,
                        &[(
                            "m",
                            &markdown::fold::reading_minutes(&shown_body[at..]).to_string(),
                        )],
                    ),
                    None => t::BODY_COLLAPSE.to_string(),
                };
                let open = folded.is_some();
                let row_key = key.to_string();
                div().pt(space::S4).flex().child(
                    ui::native::push_button(
                        ElementId::Name(format!("fold-body-{key}").into()),
                        label,
                        ui::native::PushStyle::Ghost,
                        ui::native::PushSize::Small,
                        cx,
                    )
                    // The text lines up with the body: the button's padding hangs
                    // into the gutter.
                    .ml(-space::S12)
                    .icon(ui::icons::labeled_button_sym(
                        if open {
                            Sym::ChevronDown
                        } else {
                            Sym::ChevronUp
                        },
                        ui::SymSize::INLINE,
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if open {
                            this.unfolded.insert(row_key.clone());
                        } else {
                            this.unfolded.remove(&row_key);
                        }
                        this.remeasure_key(&row_key);
                        cx.notify();
                    })),
                )
            });
            let diag = markdown::DiagramContext {
                message_id: if message.id.is_empty() {
                    message.client_msg_id.clone()
                } else {
                    message.id.clone()
                },
                topic_id: message.topic_id.clone(),
                streaming: message.streaming,
                open_code: self.code_open.contains_key(key),
            };
            let targets = self.mention_targets.clone();
            let (view, inline) = markdown::message_body_stateful_found(
                body_source,
                &targets,
                edited,
                Some(&diag),
                refs_body.as_ref(),
                find_code,
                |source| self.body_state_for(key, key, source, cx),
            );
            mark_inline = inline;
            // F15 dir auto: a body whose first strong letter is right to
            // left (Arabic, Hebrew) aligns to the right.
            let view = view.w_full().text_color(colors.text_1);
            let view = if starts_rtl {
                view.text_right().into_any_element()
            } else {
                view.into_any_element()
            };
            Some(match fold_row {
                Some(row) => div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(view)
                    .child(row)
                    .into_any_element(),
                None => view,
            })
        };
        // Sending (§7.5, §12): after 400 ms the body dims to 60 % with a
        // 14 pt spinner after it, for at least 500 ms. A normal ack is
        // faster, so my sent message does not change at all.
        let body = body.map(|b| {
            let pending = message.send_state == SendState::Pending;
            let spinner_color = colors.text_3;
            // §2.12: with no connection nothing is in flight: the message
            // waits, a still clock, until it can go.
            let queued = !matches!(
                self.services.provider.connection(),
                crate::data::ConnectionState::Online
            );
            let queued_id = ElementId::Name(format!("queued-{key}").into());
            ui::motion::busy_gate(
                ElementId::Name(format!("sending-{key}").into()),
                pending,
                move |shown| {
                    div()
                        .w_full()
                        .flex()
                        .items_end()
                        .gap(space::S6)
                        .child(
                            div()
                                .flex_shrink(1.)
                                .min_w_0()
                                .when(shown, |el| el.opacity(0.6))
                                .child(b),
                        )
                        .when(shown, |el| {
                            el.child(div().flex_none().pb(px(3.)).child(if queued {
                                div()
                                    .id(queued_id.clone())
                                    .child(
                                        ui::Sym::Waiting
                                            .icon(ui::SymSize::for_slot(theme::icon::CHIP))
                                            .text_color(spinner_color),
                                    )
                                    .tooltip(|window, cx| {
                                        gpui_component::tooltip::Tooltip::new(
                                            crate::copy::composer::QUEUED_WHEN_ONLINE,
                                        )
                                        .build(window, cx)
                                    })
                                    .into_any_element()
                            } else {
                                ui::spinner()
                                    .with_size(theme::icon::CHIP)
                                    .color(spinner_color)
                                    .into_any_element()
                            }))
                        })
                        .into_any_element()
                },
            )
            .into_any_element()
        });

        let marks = (edited && !mark_inline).then(|| {
            div()
                .t_meta()
                .text_color(colors.text_3)
                .child(t::EDITED)
                .into_any_element()
        });

        // §2.15 (owner decision v16): a failed message: the destructive
        // icon 16 and 没有发出 12 in the foreground color (the state color
        // on the icon only, as every error), then ghost sm 重试 (rotate-ccw)
        // and a ghost sm ⋯ with the row's menu (删除, 复制).
        let failed = (message.send_state == SendState::Failed).then(|| {
            use gpui_component::menu::DropdownMenu as _;
            let (menu_message, view) = (message.clone(), cx.entity().downgrade());
            let (can_edit, can_recall) = (self.can_edit(message), self.can_recall(message));
            div()
                .pt(space::S4)
                .flex()
                .items_center()
                .gap(space::S8)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S6)
                        .t_meta()
                        .text_color(colors.text_1)
                        .child(ui::icon(Sym::Failed, theme::icon::ROW, colors.danger_text))
                        .child(t::FAILED),
                )
                .child(
                    ui::native::push_button(
                        ElementId::Name(format!("retry-{key}").into()),
                        t::RETRY,
                        ui::native::PushStyle::Ghost,
                        ui::native::PushSize::Small,
                        cx,
                    )
                    .icon(ui::icon(Sym::Retry, theme::icon::ROW, colors.ink))
                    .on_click(cx.listener({
                        let message = message.clone();
                        move |this, _, _, _| this.retry(&message)
                    })),
                )
                .child(
                    ui::native::icon_button_bare(
                        ElementId::Name(format!("failed-more-{key}").into()),
                        Sym::More,
                        ui::native::IconSize::Small,
                    )
                    .named(t::MORE)
                    .dropdown_menu(move |menu, _, cx| {
                        super::menu::build(
                            menu,
                            view.clone(),
                            &menu_message,
                            can_edit,
                            can_recall,
                            false,
                            cx,
                        )
                    }),
                )
                .into_any_element()
        });

        let meta = (!grouped && v2).then(|| {
            div()
                .flex()
                .flex_col()
                .child(self.v2_meta_clock(author.as_ref(), row_clock.clone(), deleted, cx))
                .child(div().h(space::S2))
                .into_any_element()
        });
        let meta = meta.or_else(|| {
            (!grouped).then(|| {
                let name = author.as_ref().map(|m| m.name.clone()).unwrap_or_default();
                div()
                    .h(px(22.))
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .child(
                        ui::truncating("sender-name", name)
                            .flex_shrink(1.)
                            .max_w(px(160.))
                            .t_body()
                            .semibold()
                            .text_color(colors.text_1),
                    )
                    .when_some(
                        author
                            .as_ref()
                            .filter(|a| a.is_bot())
                            .and_then(|a| a.role.clone())
                            .filter(|r| !r.trim().is_empty()),
                        |el, role| {
                            el.child(
                                div()
                                    .flex_shrink(1.)
                                    .min_w(px(40.))
                                    .child(ui::RoleTag::new(role)),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_none()
                            .t_meta()
                            .tnum()
                            .text_color(colors.text_3)
                            .child(row_clock.clone()),
                    )
                    .into_any_element()
            })
        });

        let gutter_w = if v2 {
            super::v2::GUTTER
        } else {
            theme::AVATAR_SIZE
        };
        let gutter = if grouped {
            div()
                .w(gutter_w)
                .flex_none()
                .flex()
                .justify_center()
                .when(hovered, |el| {
                    el.child(
                        div()
                            .t_meta()
                            .line_height(px(22.))
                            .tnum()
                            .text_color(colors.text_3)
                            .child(row_clock),
                    )
                })
                .into_any_element()
        } else {
            self.avatar_hit(
                author.as_ref(),
                key,
                gutter_w,
                if v2 {
                    // v2: tiles and circles only; presence lives in the rail.
                    ui::MemberAvatar::new(author.as_ref(), gutter_w)
                } else {
                    // People show presence; bot tiles carry no pip in the
                    // timeline (§7.5: no status dot on every bot avatar).
                    ui::MemberAvatar::new(author.as_ref(), theme::AVATAR_SIZE)
                        .presence(author.as_ref().filter(|a| !a.is_bot()))
                },
                cx,
            )
        };

        // The toolbar stays while its emoji picker is open.
        let picking = self
            .reacting
            .as_ref()
            .is_some_and(|(k, from_pill)| k == key && !from_pill);
        let toolbar = ((hovered || picking) && !deleted && editing_is_none(self, key))
            .then(|| self.render_hover_toolbar(message, key, cx));
        let reactions = (!deleted && !message.reactions.is_empty())
            .then(|| self.render_reactions(message, key, cx));

        let view = cx.entity().downgrade();
        let row_key: SharedString = key.to_string().into();
        let hover_key = row_key.clone();
        let quote_key = row_key.clone();
        let menu_key = row_key.clone();
        div()
            .id(ElementId::Name(row_key))
            .debug_selector(|| "message-row".into())
            .relative()
            .w_full()
            .px(ROW_INSET)
            .pt(if grouped {
                space::S2
            } else if v2 {
                space::S4
            } else {
                space::S6
            })
            .pb(if v2 { space::S4 } else { space::S6 })
            .rounded(theme::radius::MD)
            .flex()
            .gap(space::S12)
            // §2.6, T2-29: the hovered row gets the muted band at 50 %, so the
            // hover toolbar belongs to a row.
            // The band stays while the row's emoji picker is open: the
            // toolbar stays too, and it must still belong to a row.
            .when(v2 && (hovered || picking) && !deleted, |el| {
                el.bg(crate::ui::native::native_colors(cx).fill.opacity(0.5))
            })
            // R2-12, E3: the row the arrow keys reached shows the kit's
            // focus ring (R1-01), distinct from the hover band.
            .when(hovered && self.keyboard_row && self.key_focused, |el| {
                el.shadow(crate::ui::native::row_focus_ring(cx))
            })
            // ⌘F: the current match's row, when its text has no mark.
            .when(find_band, |el| {
                el.bg(crate::ui::native::native_colors(cx).fill)
            })
            // The search highlight, fading out (§7.5).
            .when(self.highlight_alpha(key) > 0., |el| {
                let band = crate::ui::native::native_colors(cx).fill;
                el.bg(band.opacity(self.highlight_alpha(key)))
            })
            .on_hover(Self::track_hover(hover_key, cx))
            .child(gutter)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    // A double-click on the message replies to it (the toolbar's
                    // 回复 without aiming for it).
                    .when(
                        !deleted && editing_is_none(self, key) && !message.id.is_empty(),
                        |el| self.quote_on_double_click(el, &quote_key, cx),
                    )
                    .map(|el| {
                        if v2 {
                            el.max_w(super::v2::TEXT_MAX)
                        } else {
                            el.max_w(theme::MEASURE)
                        }
                    })
                    .flex()
                    .flex_col()
                    .children(meta)
                    .children(steps)
                    .children(above)
                    .children(body)
                    .children(marks)
                    .children(below)
                    .children(reactions)
                    .children(failed),
            )
            .children(toolbar)
            .context_menu(move |menu, _, cx| {
                super::menu::build_for_key(menu, view.clone(), &menu_key, false, cx)
            })
            .into_any_element()
    }

    /// The avatar of a message's sender, `width` wide. A click on someone
    /// else's avatar @s them in the composer, once and without a quote (回复
    /// and a double click on the message quote it); a person's avatar keeps
    /// the row's message menu off it. Normal rows and the done card share it.
    pub(super) fn avatar_hit(
        &self,
        author: Option<&Member>,
        key: &str,
        width: Pixels,
        avatar: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mention = author
            .filter(|a| self.me.as_deref() != Some(a.id.as_str()))
            .map(|a| (a.id.clone(), a.name.clone()));
        let bot_quick = author.is_some_and(|a| self.is_owner && a.is_bot() && !a.deactivated);
        let selector = format!("avatar-{key}");
        div()
            .id(ElementId::Name(format!("avatar-{key}").into()))
            .debug_selector(move || selector)
            .w(width)
            .flex_none()
            // An AI member's avatar lets the right-click through to the message menu,
            // which holds 更换电脑… for owners.
            .when(!bot_quick, |el| {
                el.on_mouse_down(gpui::MouseButton::Right, |_, _, cx| cx.stop_propagation())
            })
            .when_some(mention, |el, (id, name)| {
                let tip = if bot_quick {
                    t::AVATAR_MENTION_TIP_BOT
                } else {
                    t::AVATAR_MENTION_TIP
                };
                let tip: SharedString = fill(tip, &[("name", &name)]).into();
                el.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| this.mention(&id, cx)))
            })
            .child(avatar)
            .into_any_element()
    }

    /// A double-click inside `el` replies to the message at `key` (the
    /// toolbar's 回复 without aiming for it). Capture phase: selectable text
    /// inside takes the click for itself.
    pub(super) fn quote_on_double_click<E: gpui::InteractiveElement>(
        &self,
        el: E,
        key: &str,
        cx: &mut Context<Self>,
    ) -> E {
        let quote_key: SharedString = key.to_string().into();
        el.capture_any_mouse_down(
            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                if event.button == gpui::MouseButton::Left && event.click_count == 2 {
                    this.quote_by_key(&quote_key, cx);
                }
            }),
        )
    }

    /// The hover listener of a message row: the hovered row draws its band
    /// and toolbar; the pointer takes the row back from the keys.
    fn track_hover(
        key: SharedString,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        cx.listener(move |this, hovering: &bool, _, cx| {
            if this.is_scrolling(cx) && this.menu_open.is_none() && this.reacting.is_none() {
                if *hovering {
                    this.pending_hover = Some(key.to_string());
                } else if this.pending_hover.as_deref() == Some(key.as_ref()) {
                    this.pending_hover = None;
                }
                return;
            }
            let key = key.to_string();
            if *hovering {
                if this.hovered.as_deref() != Some(key.as_str()) {
                    this.hovered = Some(key);
                    // The pointer takes the row back from the keys.
                    this.keyboard_row = false;
                    cx.notify();
                }
            } else if this.hovered.as_deref() == Some(key.as_str()) {
                this.hovered = None;
                cx.notify();
            }
        })
    }

    /// The hover toolbar (§7.5): a level-1 capsule 18 pt above the row, at
    /// the right edge of the content box: my three most used emoji (one click
    /// reacts), add reaction (the emoji picker, most used first), then in the
    /// 群聊 开个话题 (starts the 话题 and opens it; a double-click replies) and in a
    /// 话题 reply (a quote chip in the composer), and more (the row menu,
    /// which holds only what the toolbar does not).
    fn render_hover_toolbar(
        &self,
        message: &Message,
        key: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sent = !message.id.is_empty();
        let in_chat = sent && crate::data::is_main_topic(&message.topic_id);
        let menu_message = message.clone();
        let view = cx.entity().downgrade();
        let can_edit = self.can_edit(message);
        let can_recall = self.can_recall(message);
        let tool = |id: &str, glyph: Sym| {
            ui::native::icon_button_bare(
                ElementId::Name(format!("{id}-{key}").into()),
                glyph,
                ui::native::IconSize::Regular,
            )
            .rounded(theme::radius::SM)
        };
        ui::capsule(cx)
            .id(ElementId::Name(format!("hover-bar-{key}").into()))
            .absolute()
            // It overlaps the row's top edge by 12, so most of it sits on
            // its own row's name line, not on the row above.
            .top(-space::S12)
            .right(ROW_INSET)
            .gap(space::S2)
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(sent, |el| {
                let me = self.me.clone().unwrap_or_default();
                el.children(
                    ui::emoji::ranked_array()
                        .into_iter()
                        .take(ui::emoji::QUICK_COUNT)
                        .enumerate()
                        .map(|(i, e)| {
                            let on = !message
                                .reactions
                                .iter()
                                .any(|r| r.emoji == e && r.member_ids.contains(&me));
                            let m = message.clone();
                            ui::emoji::quick_button(
                                ElementId::Name(format!("quick-react-{i}-{key}").into()),
                                e,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.react(&m, e, on, cx)))
                        }),
                )
                .child(self.reaction_picker(
                    message,
                    key,
                    false,
                    tool("react", Sym::Emoji).named(t::ADD_REACTION),
                    cx,
                ))
                // In the 群聊 a double-click replies, so the slot after the
                // emoji opens a 话题 from the message; a 话题 keeps 回复.
                .child(if in_chat {
                    let (services, m) = (self.services.clone(), message.clone());
                    tool("open-topic", Sym::OpenTopic)
                        .named(t::MENU_OPEN_TOPIC)
                        .on_click(move |_, window, cx| {
                            crate::views::nav::new_topic::start_from(&services, &m, window, cx)
                        })
                } else {
                    tool("reply", Sym::Reply)
                        .named(t::REPLY)
                        .debug_selector(|| "hover-toolbar-reply".into())
                        .on_click(cx.listener({
                            let m = message.clone();
                            move |this, _, _, cx| this.quote(&m, cx)
                        }))
                })
            })
            .child({
                let (open_view, open_key) = (cx.entity().downgrade(), key.to_string());
                tool("more", Sym::More)
                    .named(t::MORE)
                    .debug_selector(|| "hover-toolbar-more".into())
                    .dropdown_menu(move |menu, _, cx| {
                        super::menu::build(
                            menu,
                            view.clone(),
                            &menu_message,
                            can_edit,
                            can_recall,
                            true,
                            cx,
                        )
                    })
                    .on_open_change(move |open, _, cx| {
                        let key = open_key.clone();
                        let open = *open;
                        open_view
                            .update(cx, |this, cx| this.set_menu_open(&key, open, cx))
                            .ok();
                    })
            })
            .into_any_element()
    }

    /// The reactions under the body and attachments: Messages-style
    /// tapbacks (an emoji and a count in a quiet bubble, mine tinted with
    /// the accent), 4 pt apart, then the add bubble while the message is
    /// hovered. A click toggles my reaction; hovering shows the names.
    fn render_reactions(&self, message: &Message, key: &str, cx: &mut Context<Self>) -> AnyElement {
        let me = self.me.clone().unwrap_or_default();
        let name = |id: &str| {
            self.members_by_id
                .get(id)
                .map(|m| m.name.clone())
                .unwrap_or_default()
        };
        let pills = message
            .reactions
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let names: Vec<String> = r.member_ids.iter().map(|id| name(id)).collect();
                let mine = r.member_ids.contains(&me);
                let known: Vec<&str> = names
                    .iter()
                    .filter(|n| !n.is_empty())
                    .map(String::as_str)
                    .collect();
                let tip = fill(
                    t::REACTED_BY,
                    &[("names", &known.join("、")), ("emoji", &r.emoji)],
                );
                let emoji = r.emoji.clone();
                let m = message.clone();
                let bubble = super::tapback::bubble(
                    ElementId::Name(format!("reaction-{key}-{i}").into()),
                    r.emoji.clone().into(),
                    r.member_ids.len(),
                    mine,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.react(&m, &emoji, !mine, cx);
                }));
                super::tapback::with_names(
                    ElementId::Name(format!("reaction-names-{key}-{i}").into()),
                    bubble,
                    tip.into(),
                )
            })
            .collect::<Vec<_>>();
        // The add bubble shows on the hovered message (or while its picker
        // is open); it keeps its place so the line never reflows.
        let show_add = self.hovered.as_deref() == Some(key)
            || self.reacting.as_ref() == Some(&(key.to_string(), true));
        let add = self.reaction_picker(
            message,
            key,
            true,
            super::tapback::add_bubble(ElementId::Name(format!("reaction-add-{key}").into()), cx)
                .named(t::ADD_REACTION),
            cx,
        );
        // The add bubble rides with the last reaction in one unbreakable
        // group, so the hidden bubble never wraps onto a blank line of its own.
        let mut pills = pills;
        let last = pills.pop();
        div()
            .mt(space::S4)
            .flex()
            .flex_wrap()
            .gap(space::S4)
            .children(pills)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(space::S4)
                    .children(last)
                    .child(div().when(!show_add, |el| el.invisible()).child(add)),
            )
            .into_any_element()
    }

    /// The emoji picker (the composer's grid) in a popover on `trigger`:
    /// the hover toolbar's add reaction, or the add pill (`from_pill`).
    /// Picking an emoji adds my reaction, or removes it when it is there.
    fn reaction_picker(
        &self,
        message: &Message,
        key: &str,
        from_pill: bool,
        trigger: Button,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.reacting.as_ref() == Some(&(key.to_string(), from_pill));
        let view = cx.entity().downgrade();
        let me = self.me.clone().unwrap_or_default();
        let m = message.clone();
        let close = cx.entity().downgrade();
        let open_key = key.to_string();
        let picker_key = key.to_string();
        let popover = Popover::new(ElementId::Name(
            format!("react-picker-{key}-{from_pill}").into(),
        ))
        .anchor(if from_pill {
            gpui::Anchor::BottomLeft
        } else {
            gpui::Anchor::TopRight
        })
        .appearance(false)
        .trigger(gpui_component::Selectable::selected(trigger, open))
        .open(open)
        .on_open_change(move |open, _, cx| {
            let key = open_key.clone();
            let open = *open;
            close
                .update(cx, |this, cx| {
                    this.reacting = open.then_some((key, from_pill));
                    this.react_pointer[1] = false;
                    cx.notify();
                })
                .ok();
        })
        .content(move |_, _, cx| {
            let view = view.clone();
            let m = m.clone();
            let me = me.clone();
            let dismiss = view.clone();
            let pointer = view.clone();
            let pointer_key = picker_key.clone();
            ui::menu_surface(cx)
                .id("react-picker-panel")
                .when(!from_pill, |el| {
                    el.on_hover(move |hovered, _, cx| {
                        let key = pointer_key.clone();
                        let hovered = *hovered;
                        pointer
                            .update(cx, |this, cx| this.react_pointer(1, hovered, &key, cx))
                            .ok();
                    })
                })
                .w(ui::emoji::picker_width())
                .flex_row()
                .flex_wrap()
                .on_mouse_down_out(move |_, _, cx| {
                    dismiss
                        .update(cx, |this, cx| {
                            this.reacting = None;
                            cx.notify();
                        })
                        .ok();
                })
                // The ones I use most come first.
                .children(
                    ui::emoji::ranked_array()
                        .into_iter()
                        .enumerate()
                        .map(|(i, e)| {
                            let view = view.clone();
                            let m = m.clone();
                            let on = !m
                                .reactions
                                .iter()
                                .any(|r| r.emoji == e && r.member_ids.contains(&me));
                            ui::emoji::picker_cell(("react-emoji", i), e, cx).on_click(
                                move |_, _, cx| {
                                    view.update(cx, |this, cx| {
                                        this.reacting = None;
                                        this.react(&m, e, on, cx);
                                    })
                                    .ok();
                                },
                            )
                        }),
                )
        });
        if from_pill {
            return popover.into_any_element();
        }
        // The hover toolbar's add reaction opens every emoji as soon as the
        // pointer rests on it; a click still toggles it. It closes on a pick,
        // a click outside, or once the pointer has left both the button and
        // the picker.
        let hover = cx.entity().downgrade();
        let hover_key = key.to_string();
        div()
            .id(ElementId::Name(format!("react-hover-{key}").into()))
            .on_hover(move |hovered, _, cx| {
                let key = hover_key.clone();
                let hovered = *hovered;
                hover
                    .update(cx, |this, cx| this.react_pointer(0, hovered, &key, cx))
                    .ok();
            })
            .child(popover)
            .into_any_element()
    }

    /// The pointer entered or left the hover toolbar's add reaction
    /// (`slot` 0, which opens the picker) or its picker (`slot` 1). Once it
    /// is over neither, the picker closes after [`theme::motion::HOVER_LEAVE`].
    /// The hover toolbar's 更多 menu of row `key` opened or closed. While it
    /// is open the row keeps its toolbar, so the menu anchored to it stays
    /// when the pointer leaves the row for the menu below.
    pub(super) fn set_menu_open(&mut self, key: &str, open: bool, cx: &mut Context<Self>) {
        if open {
            self.menu_open = Some(key.to_string());
        } else if self.menu_open.as_deref() == Some(key) {
            self.menu_open = None;
        }
        cx.notify();
    }

    fn react_pointer(&mut self, slot: usize, hovered: bool, key: &str, cx: &mut Context<Self>) {
        self.react_pointer[slot] = hovered;
        let want = Some((key.to_string(), false));
        if hovered {
            self.react_leave = None;
            if slot == 0 && self.reacting != want {
                self.reacting = want;
                self.react_pointer[1] = false;
                cx.notify();
            }
            return;
        }
        if self.react_pointer.iter().any(|&p| p) || self.reacting != want {
            return;
        }
        self.react_leave = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(theme::motion::HOVER_LEAVE)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.react_leave = None;
                if !this.react_pointer.iter().any(|&p| p) && this.reacting == want {
                    this.reacting = None;
                    cx.notify();
                }
            });
        }));
    }

    /// Adds (`on`) or removes my reaction.
    pub(super) fn react(
        &mut self,
        message: &Message,
        emoji: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        if message.id.is_empty() {
            return;
        }
        if on {
            ui::emoji::record_use(emoji);
        }
        self.services
            .provider
            .react(&message.group_id, &message.topic_id, &message.id, emoji, on);
        cx.notify();
    }

    /// The thread-start block of the v2 page (COMPLETENESS §2.17): a 40 pt
    /// symbol box, the 话题 title and `Joye 在 开发 发起 · 今天 09:12`. It
    /// sits at the top of the list, so a short 话题 reads from the top.
    fn card_seen_v1(&self, message: &Message) -> bool {
        self.services
            .provider
            .card(&message.group_id, &message.id)
            .is_some()
    }

    fn card_seen_v2(&self, message: &Message) -> bool {
        self.services
            .provider
            .card_v2(&message.group_id, &message.id)
            .is_some()
    }

    /// A 话题 with no messages (§2.17, R2-01): the start block 24 under the
    /// header, then a compact empty line (§2.13), or 3 message skeleton rows
    /// while the first page loads, then the cards of members at work.
    pub(super) fn render_empty_thread(
        &mut self,
        topic: &Topic,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let start = self.render_start_v2(topic, cx);
        let body: AnyElement = if self.provider_loading {
            div()
                .px(ROW_INSET)
                .child(ui::native::skeleton_rows(
                    ui::native::SkeletonKind::Message,
                    3,
                ))
                .into_any_element()
        } else {
            div()
                .px(ROW_INSET)
                .child(ui::native::EmptyLine::new(t::THREAD_EMPTY).icon(Sym::AskAside))
                .into_any_element()
        };
        let plans = self.render_plans(cx);
        div()
            .id("timeline-empty")
            .size_full()
            .overflow_y_scroll()
            .pt(space::S24)
            .pb(space::S24)
            .pl(super::v2::LEADING - ROW_INSET)
            .pr(super::v2::SIDE - ROW_INSET)
            .flex()
            .flex_col()
            .gap(space::S16)
            .child(start)
            .child(body)
            .children(plans)
            .into_any_element()
    }

    fn render_start_v2(&self, topic: &Topic, cx: &mut Context<Self>) -> AnyElement {
        use crate::ui::native::{NativeType as _, native_colors};
        let n = native_colors(cx);
        let starter = self
            .members_by_id
            .get(&topic.created_by)
            .map(|m| m.name.clone())
            .unwrap_or_default();
        let group = self
            .open_group
            .as_ref()
            .filter(|g| g.id == topic.group_id)
            .cloned()
            .or_else(|| {
                self.services
                    .provider
                    .groups()
                    .into_iter()
                    .find(|g| g.id == topic.group_id)
            });
        let chat = crate::data::is_main_topic(&topic.id);
        let who = match &group {
            // The 群聊 has no starter: it says what it is for.
            Some(g) if chat && g.dm_peer.is_none() => fill(
                t::CHAT_START_GROUP,
                &[("group", &crate::copy::isolate(&g.name))],
            ),
            _ if chat => t::CHAT_START_DM.to_string(),
            Some(g) if g.dm_peer.is_none() && !g.name.is_empty() => fill(
                t::STARTED_IN,
                &[
                    ("starter", &crate::copy::isolate(&starter)),
                    ("group", &crate::copy::isolate(&g.name)),
                ],
            ),
            _ => fill(
                t::STARTED_LINE_NO_OWNER,
                &[("starter", &crate::copy::isolate(&starter))],
            ),
        };
        let when = (!chat)
            .then_some(())
            .and_then(|_| model::local_day(topic.created_at))
            .map(|day| {
                format!(
                    "{} {}",
                    model::day_label(day, crate::selftest::clock::local_now().date_naive()),
                    model::clock(topic.created_at)
                )
            });
        let (title, untitled) = match &group {
            // The 群聊 is called by its 群 (a 私聊 by the peer's name).
            Some(g) if chat => (g.name.clone(), false),
            _ => crate::views::sidebar::topic_display_title(&topic.title),
        };
        // A DM opens with the peer's avatar 40, a 群 话题 with the 40 icon
        // box (§2.17, T2-15).
        let peer = group
            .as_ref()
            .and_then(|g| g.dm_peer.as_deref())
            .and_then(|id| self.members_by_id.get(id).cloned());
        let media: AnyElement = match &peer {
            Some(m) => ui::MemberAvatar::new(Some(m), crate::ui::native::tokens::avatar::LG)
                .into_any_element(),
            None => crate::ui::native::icon_box(Sym::Topic, cx).into_any_element(),
        };
        let actions = self.start_actions(topic, peer.is_none(), cx);
        div()
            .mx(ROW_INSET)
            .pb(space::S8)
            .flex()
            .flex_col()
            .gap(space::S12)
            .child(media)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S4)
                    .child(
                        div()
                            .n_title2()
                            .text_color(if untitled { n.secondary } else { n.label })
                            .line_clamp(2)
                            .child(title),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .n_body()
                            .text_color(n.secondary)
                            .child(div().min_w_0().one_line().child(who))
                            .children(
                                when.map(|w| {
                                    div().flex_none().n_figures().child(format!(" · {w}"))
                                }),
                            ),
                    ),
            )
            .child(actions)
            .into_any_element()
    }

    /// The suggested actions of the thread-start block (§2.17, owner
    /// decision v14): one row of outline sm buttons, so a short thread
    /// that stays top-anchored opens with what to do next instead of a
    /// blank column. 交代给成员 puts `@` in the composer; 添加成员… opens the
    /// 群's add-members sheet; neither shows in a 私聊 (its one peer is the
    /// member you already talk to); a 话题 there offers 添加文件, the
    /// composer's file picker, so its block is never a bare title (A1).
    fn start_actions(&self, topic: &Topic, in_group: bool, cx: &mut Context<Self>) -> AnyElement {
        use crate::ui::native::{PushSize, PushStyle, push_button};
        let assign = in_group.then(|| {
            push_button(
                "start-assign",
                t::START_ASSIGN,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .icon(ui::sym(
                Sym::Mention,
                ui::SymSize::INLINE,
                theme::colors(cx).ink,
            ))
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::app::MentionInComposer), cx)
            })
        });
        let add = in_group.then(|| {
            let services = self.services.clone();
            let group_id = topic.group_id.clone();
            push_button(
                "start-add-members",
                t::START_ADD_MEMBERS,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .icon(ui::sym(
                Sym::Invite,
                ui::SymSize::INLINE,
                theme::colors(cx).ink,
            ))
            .on_click(move |_, window, cx| {
                let name = services
                    .provider
                    .groups()
                    .into_iter()
                    .find(|g| g.id == group_id)
                    .map(|g| g.name)
                    .unwrap_or_default();
                crate::views::nav::dialogs::open_add_members(
                    services.clone(),
                    group_id.clone(),
                    name,
                    window,
                    cx,
                )
            })
        });
        // The 群聊 has no inspector; its start block offers 新话题 instead.
        let chat = crate::data::is_main_topic(&topic.id);
        let new_topic = chat.then(|| {
            push_button(
                "start-new-topic",
                t::START_NEW_TOPIC,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .icon(ui::sym(
                Sym::Compose,
                ui::SymSize::INLINE,
                theme::colors(cx).ink,
            ))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::app::NewTopic), cx))
        });
        let attach = (!in_group && !chat).then(|| {
            push_button(
                "start-attach",
                crate::copy::composer::ATTACH,
                PushStyle::Outline,
                PushSize::Small,
                cx,
            )
            .icon(ui::sym(
                Sym::Attach,
                ui::SymSize::INLINE,
                theme::colors(cx).ink,
            ))
            .on_click(|_, window, cx| {
                window.dispatch_action(Box::new(crate::app::AttachInComposer), cx)
            })
        });
        div()
            .pt(space::S4)
            .flex()
            .flex_wrap()
            .gap(space::S8)
            .children(assign)
            .children(add)
            .children(new_topic)
            .children(attach)
            .into_any_element()
    }

    /// The topic start block (§8.1): the responsible member at 48 pt, the
    /// title in `display` (two lines at most), `Joye 发起 · Taro 负责 · 今天
    /// 14:05`, and a 1 pt rule under it.
    fn render_start(&self, topic: &Topic, cx: &mut Context<Self>) -> AnyElement {
        let colors = theme::colors(cx);
        let name = |id: &str| {
            self.members_by_id
                .get(id)
                .map(|m| m.name.clone())
                .unwrap_or_default()
        };
        let starter = name(&topic.created_by);
        let people = match &topic.owner_id {
            Some(owner) => fill(
                t::STARTED_LINE,
                &[("starter", &starter), ("owner", &name(owner))],
            ),
            None => fill(t::STARTED_LINE_NO_OWNER, &[("starter", &starter)]),
        };
        let when = match model::local_day(topic.created_at) {
            Some(day) => format!(
                "{} {}",
                model::day_label(day, crate::selftest::clock::local_now().date_naive()),
                model::clock(topic.created_at)
            ),
            None => String::new(),
        };
        let lead_id = topic.owner_id.as_deref().unwrap_or(&topic.created_by);
        let lead = self.members_by_id.get(lead_id);
        let (title, untitled) = crate::views::sidebar::topic_display_title(&topic.title);
        // How far the top of row 0 is scrolled out of view: each part of
        // the block fades as it reaches the top edge, so no half-cut title
        // or meta line shows under the header (§4.4).
        let cut = self.start_cut;
        let title_h = self.start_title_h.clone();
        let fade = StartFade::at(cut, title_h.get());
        div()
            .mx(ROW_INSET)
            .pt(space::S8)
            .pb(space::S16)
            .border_b_1()
            .border_color(colors.border)
            .flex()
            .flex_col()
            .child(
                div()
                    .mb(space::S12)
                    .opacity(fade.avatar)
                    .child(ui::MemberAvatar::new(lead, theme::size::AVATAR_START)),
            )
            .child(
                div()
                    .relative()
                    .t_display()
                    .text_color(if untitled {
                        colors.text_2
                    } else {
                        colors.text_1
                    })
                    .line_clamp(2)
                    .opacity(fade.title)
                    .child(title)
                    .child(
                        gpui::canvas(
                            move |bounds, _, _| title_h.set(bounds.size.height),
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    ),
            )
            .child(
                div()
                    .mt(space::S8)
                    .opacity(fade.meta)
                    .min_w(px(0.))
                    .flex()
                    .t_small()
                    .text_color(colors.text_2)
                    .child(div().min_w(px(0.)).one_line().child(people))
                    .when(!when.is_empty(), |el| {
                        el.child(div().flex_none().tnum().child(format!(" · {when}")))
                    }),
            )
            .into_any_element()
    }

    fn render_editor(
        &self,
        input: &gpui::Entity<gpui_component::input::TextareaState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = theme::colors(cx);
        div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .py(space::S2)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    this.cancel_edit(cx);
                }
            }))
            .child(
                div()
                    .rounded(theme::radius::FIELD)
                    .border_1()
                    .border_color(colors.focus_border)
                    .shadow(colors.focus_halo())
                    .bg(colors.content)
                    .px(space::S12 - crate::ui::composer::EDITOR_INSET)
                    .py(space::S8)
                    .t_body()
                    .child(crate::ui::placeholder_input(
                        Textarea::new(input)
                            .appearance(false)
                            .xsmall()
                            .p_0()
                            .t_body(),
                        window,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap(space::S8)
                    .child(
                        ui::native::push_button(
                            "edit-save",
                            common::SAVE,
                            ui::native::PushStyle::Default,
                            ui::native::PushSize::Small,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
                    )
                    .child(
                        ui::native::push_button(
                            "edit-cancel",
                            common::CANCEL,
                            ui::native::PushStyle::Outline,
                            ui::native::PushSize::Small,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn can_edit(&self, message: &Message) -> bool {
        !message.id.is_empty()
            && message.deleted_at.is_none()
            && message.send_state == SendState::Sent
            && !message.streaming
            && Some(message.author_id.as_str()) == self.me.as_deref()
    }

    /// 撤回: only my own sent messages, within [`RECALL_WINDOW_MS`] of
    /// sending. Nobody, owners included, takes back someone else's message.
    pub(super) fn can_recall(&self, message: &Message) -> bool {
        !message.id.is_empty()
            && message.deleted_at.is_none()
            && Some(message.author_id.as_str()) == self.me.as_deref()
            && crate::selftest::clock::now_ms().saturating_sub(message.created_at)
                < RECALL_WINDOW_MS
    }

    pub(super) fn retry(&mut self, message: &Message) {
        self.services
            .provider
            .retry_send(&message.group_id, &message.client_msg_id);
    }

    /// Opens the hover toolbar's emoji picker on row `ix` (screenshot scenes).
    pub fn preview_reacting(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.reacting = self
            .messages
            .get(ix)
            .map(|m| (model::key(m).to_string(), false));
        cx.notify();
    }

    /// Shows the hover toolbar on row `ix` (screenshot scenes).
    /// Scene: the long answer of message `ix` shown whole.
    pub fn preview_unfold(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(m) = self.messages.get(ix) {
            let key = model::key(m).to_string();
            self.unfolded.insert(key.clone());
            self.remeasure_key(&key);
            cx.notify();
        }
    }

    pub fn preview_hover(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.scrolling_until = None;
        self.pending_hover = None;
        self.scroll_hover_task = None;
        self.hovered = self.messages.get(ix).map(|m| model::key(m).to_string());
        cx.notify();
    }
}

fn editing_is_none(view: &TimelineView, key: &str) -> bool {
    view.editing.as_ref().is_none_or(|e| e.key != key)
}

/// The date divider (§7.5): `12/16 500 text-3` centered between two 0.5 pt
/// `sep` lines across the content box; 16 pt above, 4 below.
fn date_divider(at: crate::data::Millis, cx: &App) -> impl IntoElement {
    let colors = theme::colors(cx);
    let label = model::local_day(at)
        .map(|day| model::day_label(day, crate::selftest::clock::local_now().date_naive()))
        .unwrap_or_default();
    div()
        .mx(ROW_INSET)
        .mt(space::S16)
        .mb(space::S4)
        .h(px(20.))
        .flex()
        .items_center()
        .gap(space::S12)
        .t_meta_medium()
        .text_color(colors.text_3)
        .child(div().flex_1().h(theme::HAIRLINE).bg(colors.sep))
        .child(label)
        .child(div().flex_1().h(theme::HAIRLINE).bg(colors.sep))
}

/// The new-messages divider: a neutral hairline (the separator token) with
/// `新消息` in 12/500 `secondary` at the trailing end. Never a state color:
/// red means a problem in this app, and an unread marker is not one.
fn new_messages_divider(cx: &App) -> impl IntoElement {
    let colors = theme::colors(cx);
    let n = crate::ui::native::native_colors(cx);
    div()
        .mx(ROW_INSET)
        .mt(space::S16)
        .mb(space::S4)
        .h(px(20.))
        .flex()
        .items_center()
        .gap(space::S8)
        .t_meta_medium()
        .text_color(n.secondary)
        .child(div().flex_1().h(theme::HAIRLINE).bg(colors.sep))
        .child(t::NEW_MESSAGES)
}

/// Opacity of the start block's parts while row 0 scrolls out at the top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StartFade {
    pub avatar: f32,
    pub title: f32,
    pub meta: f32,
}

impl StartFade {
    /// Row 0's top 16 pt, then the block's 8 pt padding.
    const AVATAR_TOP: f32 = 24.;
    /// A part starts to fade this far before it reaches the top edge, and
    /// is gone when it gets there: the top fade already covers this band,
    /// and a part at the edge would show as a ghost line under the header.
    const LEAD: f32 = 20.;
    /// Cut of a part at which it is gone.
    const GONE: f32 = 0.;

    /// `cut`: how much of row 0 is above the viewport; `title_h`: the
    /// title's height (30 per line).
    pub(super) fn at(cut: Pixels, title_h: Pixels) -> Self {
        let cut = f32::from(cut);
        let part = |top: f32| ((top + Self::GONE - cut) / (Self::LEAD + Self::GONE)).clamp(0., 1.);
        let avatar_top = Self::AVATAR_TOP;
        let title_top = avatar_top + f32::from(theme::size::AVATAR_START) + f32::from(space::S12);
        let meta_top = title_top + f32::from(title_h) + f32::from(space::S8);
        Self {
            avatar: part(avatar_top),
            title: part(title_top),
            meta: part(meta_top),
        }
    }
}

#[cfg(test)]
mod start_fade_tests {
    use super::*;

    #[test]
    fn whole_block_shows_at_the_top() {
        let f = StartFade::at(px(0.), px(30.));
        assert_eq!((f.avatar, f.title, f.meta), (1., 1., 1.));
    }

    #[test]
    fn a_half_cut_title_is_hidden_and_the_meta_line_stays() {
        // Title top is at 24 + 40 + 12 = 76; half of a one-line title (15 pt) is cut.
        let f = StartFade::at(px(91.), px(30.));
        assert_eq!(f.avatar, 0.);
        assert_eq!(f.title, 0.);
        assert_eq!(f.meta, 1.);
    }

    #[test]
    fn a_half_cut_meta_line_is_hidden() {
        // Meta top is at 76 + 60 + 8 = 144 under a two-line title.
        let f = StartFade::at(px(154.), px(60.));
        assert_eq!(f.meta, 0.);
        let f = StartFade::at(px(122.), px(60.));
        assert!(f.meta > 0.9);
    }
}
