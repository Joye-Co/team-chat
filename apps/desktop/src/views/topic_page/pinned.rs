//! The banner above the composer (§2.15, §2.16): the newest open ask for
//! me in this 话题, in the Alert anatomy. A review of the 话题's change
//! shows 看改动, 要求修改… and the default 批准合并; another ask offers 查看,
//! which scrolls to its card (the card holds its buttons). Once I
//! answer, the controls give way to a one-line record that rises in with its
//! check drawn, and 撤回 while my approval is still queued on this computer
//! (撤回 can take back only a queued answer).

use gpui::{
    AnyElement, ClickEvent, Context, ElementId, IntoElement, ParentElement, SharedString, Styled,
    Window, div,
};

use super::TopicPage;
use crate::{
    app::RightPane,
    copy::{common, fill, topic_rail as c},
    data::{
        AdminError, AdminReply, Millis,
        v2::{AskItem, AskKind, ChangeState},
    },
    ui::{
        Sym,
        native::{Alert, AlertTone, PushSize, PushStyle, native_colors, push_button},
    },
    views::shell::{clock, member_name},
};

/// What the pinned card shows.
#[derive(Clone)]
pub(super) enum Pinned {
    /// Review of the 话题's change: PR number, files, who merges.
    Review {
        number: u32,
        files: u32,
        merger: String,
        message_id: Option<String>,
    },
    /// Another ask: its card in the thread holds the buttons.
    Ask { ask: AskItem },
    /// My answer, or someone's: the one-line record. `merging` while the
    /// approved change merges (never a done check before it is merged).
    Record {
        text: String,
        at: Millis,
        withdraw: bool,
        merging: bool,
    },
}

/// 撤回 shows on my approval only while it is queued here and the change has
/// not merged: once the server stored it, it cannot be taken back.
fn can_withdraw(mine: bool, state: ChangeState, queued: bool) -> bool {
    mine && queued && state != ChangeState::Merged
}

/// A name in the banner's text (T-20, X-01): no leading emoji, as beside an
/// avatar, and an RTL name isolated so it cannot turn the line around.
fn banner_name(services: &crate::app::Services, id: &str) -> String {
    crate::copy::isolate(crate::ui::avatar::name_beside_avatar(&member_name(
        services, id,
    )))
}

/// `刚刚` within a minute, else the clock; `None` for a missing time
/// (never `01-01`).
fn when(at: Millis) -> Option<String> {
    crate::views::shell::known(at)?;
    let now = crate::selftest::clock::utc_now().timestamp_millis();
    Some(if (now - at).abs() < 60_000 {
        common::JUST_NOW.to_string()
    } else {
        clock(at)
    })
}

impl TopicPage {
    fn pinned_state(&self, g: &str, t: &str) -> Option<Pinned> {
        let p = &self.services.provider;
        let me = self.services.me();
        let changes = p.topic_changes(g, t);
        let topic = p.topic(g, t);
        let merger = topic
            .as_ref()
            .and_then(|x| x.owner_id.clone())
            .map(|id| banner_name(&self.services, &id))
            .unwrap_or_default();
        if let (Some((by, at)), Some(ch)) = (p.changes_approval(g, t), changes.as_ref())
            && matches!(ch.state, ChangeState::Merging | ChangeState::Merged)
        {
            let mine = me.as_deref() == Some(by.as_str());
            let text = match ch.state {
                ChangeState::Merged => fill(c::MERGED_LINE, &[("name", &merger)]),
                _ if mine => fill(c::APPROVED_YOU, &[("name", &merger)]),
                _ => fill(
                    c::APPROVED_BY,
                    &[
                        ("who", &banner_name(&self.services, &by)),
                        ("name", &merger),
                    ],
                ),
            };
            return Some(Pinned::Record {
                text,
                at,
                withdraw: can_withdraw(mine, ch.state, p.changes_approval_queued(g, t)),
                merging: ch.state == ChangeState::Merging,
            });
        }
        let ask = p.pinned_ask(g, t)?;
        if ask.kind == AskKind::Review
            && let Some(ch) = changes
        {
            return Some(Pinned::Review {
                number: ch.number,
                files: ch.files,
                merger,
                message_id: ask.message_id.clone(),
            });
        }
        // My press on the ask's card is the record.
        if let Some(id) = &ask.message_id {
            let mine = me.as_deref();
            if let Some(press) = p
                .card_presses(g, id)
                .into_iter()
                .rev()
                .find(|x| Some(x.actor_id.as_str()) == mine)
            {
                return Some(Pinned::Record {
                    text: fill(
                        c::CHOSE_YOU,
                        &[("label", press.label.as_deref().unwrap_or(&press.action_id))],
                    ),
                    at: press.at,
                    withdraw: false,
                    merging: false,
                });
            }
        }
        Some(Pinned::Ask { ask })
    }

    /// The card of message `id` holds the ask's answer controls (a question
    /// or actions), so it can stand in for the banner while it is on screen.
    /// A review needs the card's own 批准合并; another ask, its question or
    /// any action.
    fn card_answers_here(&self, g: &str, id: &str, review: bool) -> bool {
        let p = &self.services.provider;
        let approve = |label: &str| label == c::APPROVE_MERGE;
        if let Some(card) = p.card_v2(g, id) {
            let actions = card.card.actions.clone().unwrap_or_default();
            return if review {
                actions.iter().any(|a| approve(&a.label))
            } else {
                card.card.ask.is_some() || !actions.is_empty()
            };
        }
        p.card(g, id).is_some_and(|card| {
            let actions = card.actions.clone().unwrap_or_default();
            if review {
                actions.iter().any(|a| approve(&a.label))
            } else {
                !actions.is_empty()
            }
        })
    }

    fn approve(&mut self, g: String, t: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned_busy {
            return;
        }
        self.pinned_cache = None;
        let reply = self.services.provider.approve_changes(&g, &t);
        self.await_pinned(reply, c::APPROVE_REFUSED, window, cx);
    }

    fn withdraw(&mut self, g: String, t: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned_busy {
            return;
        }
        self.pinned_cache = None;
        let reply = self.services.provider.withdraw_changes_approval(&g, &t);
        self.await_pinned(reply, c::WITHDRAW_REFUSED, window, cx);
    }

    /// Holds the banner's button busy until `reply` answers; a refusal blocks with an alert
    /// titled `refused` (the banner stays as it was, so the press never looks like nothing).
    fn await_pinned(
        &mut self,
        reply: AdminReply<()>,
        refused: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pinned_busy = true;
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let result = reply.await.unwrap_or(Err(AdminError::Other));
            let _ = this.update(cx, |this, cx| {
                this.pinned_busy = false;
                this.pinned_cache = None;
                cx.notify();
            });
            if let Err(e) = result {
                let _ = handle.update(cx, |_, window, cx| {
                    crate::views::nav::dialogs::error_alert(
                        refused,
                        crate::views::settings::widgets::error_text(e),
                        |_, _| {},
                        window,
                        cx,
                    )
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn request_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self
            .services
            .nav
            .read(cx)
            .topic
            .clone()
            .and_then(|(g, t)| self.services.provider.topic(&g, &t))
            .and_then(|t| t.owner_id)
            .map(|id| member_name(&self.services, &id));
        self.composer.update(cx, |composer, cx| {
            if let Some(name) = owner {
                composer.insert_text(&format!("@{name} "), window, cx);
            }
        });
    }

    /// The banner above the composer (§2.15, §2.16), or `None` when
    /// nothing waits on me here: the Alert anatomy at x 288–1096 (radius 10,
    /// a 1 px border, px 16, py 12, a 16 state icon, title 14 medium,
    /// description 14 muted, sm actions at the right). An ask whose card is
    /// in the thread offers 查看 only: the card stays the one surface of
    /// its actions.
    pub(super) fn render_pinned(
        &mut self,
        g: &str,
        t: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let k = native_colors(cx);
        let state = match &self.pinned_cache {
            Some(((cg, ct), cached)) if cg == g && ct == t => cached.clone(),
            _ => {
                let s = self.pinned_state(g, t);
                self.pinned_cache = Some(((g.to_string(), t.to_string()), s.clone()));
                s
            }
        }?;
        // R2-09, A5: while the ask's card is on screen it is the one surface
        // of its question and actions; the banner shows again once the card
        // scrolls away.
        let card_id = match &state {
            Pinned::Review { message_id, .. } => message_id.clone().map(|id| (id, true)),
            Pinned::Ask { ask } => ask.message_id.clone().map(|id| (id, false)),
            Pinned::Record { .. } => None,
        };
        let timeline = self.timeline.read(cx);
        let hidden = match card_id {
            Some((id, review)) => {
                self.card_answers_here(g, &id, review) && timeline.shows_card(&id)
            }
            // T-10: a 话题-level ask (no card of its own) never pins while an
            // ask card of this 话题 is on screen: that card is the question.
            None => {
                !matches!(state, Pinned::Record { .. })
                    && self.services.me().is_some_and(|me| {
                        timeline.cards_on_screen().any(|id| {
                            crate::data::card_waits_on(&*self.services.provider, g, id, &me)
                        })
                    })
            }
        };
        if hidden {
            return None;
        }
        let (g, t) = (g.to_string(), t.to_string());
        let busy = self.pinned_busy;
        let sm = |id: &str, label: &str, style: PushStyle, cx: &mut Context<Self>| {
            push_button(
                ElementId::Name(SharedString::from(id.to_string())),
                label.to_string(),
                style,
                PushSize::Small,
                cx,
            )
        };
        let body: AnyElement =
            match state {
                Pinned::Record {
                    text,
                    at,
                    withdraw,
                    merging,
                } => {
                    let mut alert = Alert::new(if merging { Sym::Merge } else { Sym::Done }, text)
                        .icon_color(if merging { k.blue } else { k.green });
                    if let Some(when) = when(at) {
                        alert = alert.description(when);
                    }
                    if withdraw {
                        alert = alert.action(
                            sm("pinned-withdraw", c::WITHDRAW, PushStyle::Outline, cx)
                                .loading(busy)
                                .on_click(cx.listener({
                                    let (g, t) = (g.clone(), t.clone());
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.withdraw(g.clone(), t.clone(), window, cx)
                                    }
                                })),
                        );
                    }
                    alert.into_any_element()
                }
                Pinned::Review {
                    number,
                    files,
                    merger,
                    ..
                } => Alert::new(
                    Sym::NeedsYou,
                    fill(c::REVIEW_TITLE, &[("n", &number.to_string())]),
                )
                .tone(AlertTone::Warning)
                .description(fill(
                    c::REVIEW_LINE,
                    &[("files", &files.to_string()), ("name", &merger)],
                ))
                .action(
                    sm("pinned-see-changes", c::SEE_CHANGES, PushStyle::Outline, cx).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.services
                                .nav
                                .update(cx, |nav, cx| nav.set_right_pane(RightPane::Changes, cx));
                        }),
                    ),
                )
                .action(
                    sm(
                        "pinned-request",
                        c::REQUEST_CHANGES_MORE,
                        PushStyle::Outline,
                        cx,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.request_changes(window, cx),
                    )),
                )
                .action(
                    sm("pinned-approve", c::APPROVE_MERGE, PushStyle::Default, cx)
                        .loading(busy)
                        .on_click(cx.listener({
                            let (g, t) = (g.clone(), t.clone());
                            move |this, _: &ClickEvent, window, cx| {
                                this.approve(g.clone(), t.clone(), window, cx)
                            }
                        })),
                )
                .into_any_element(),
                Pinned::Ask { ask } => {
                    let from = fill(
                        c::ASK_FROM,
                        &[("name", &banner_name(&self.services, &ask.from))],
                    );
                    let line = match when(ask.at) {
                        Some(at) => format!("{from} · {at}"),
                        None => from,
                    };
                    // The title is the card's question, so banner and card never
                    // disagree; the ask's own title only when there is no card.
                    let title = ask
                        .message_id
                        .as_deref()
                        .and_then(|id| {
                            let p = &self.services.provider;
                            p.card_v2(&g, id)
                                .map(|c| c.card.title.clone())
                                .or_else(|| p.card(&g, id).map(|c| c.title.clone()))
                        })
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or_else(|| ask.title.clone());
                    let mut alert = Alert::new(Sym::NeedsYou, title)
                        .tone(AlertTone::Warning)
                        .description(line);
                    if ask.message_id.is_none() {
                        // No card to open: 回答 starts the reply to the asker.
                        let from = member_name(&self.services, &ask.from);
                        alert = alert.action(
                            sm("pinned-answer", c::ANSWER, PushStyle::Outline, cx).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    let text = format!("@{from} ");
                                    this.composer.update(cx, |composer, cx| {
                                        composer.insert_text(&text, window, cx)
                                    });
                                }),
                            ),
                        );
                    }
                    if let Some(id) = ask.message_id.clone() {
                        let (g, t) = (g.clone(), t.clone());
                        alert = alert.action(
                            sm("pinned-see", c::SEE_QUESTION_SHORT, PushStyle::Outline, cx)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let (g, t, id) = (g.clone(), t.clone(), id.clone());
                                    this.services
                                        .nav
                                        .update(cx, |nav, cx| nav.open_message(g, t, id, 0, cx));
                                })),
                        );
                    }
                    alert.into_any_element()
                }
            };
        let _ = window;
        Some(div().w_full().child(body).into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_my_queued_approval_can_be_withdrawn() {
        assert!(can_withdraw(true, ChangeState::Merging, true));
        assert!(!can_withdraw(true, ChangeState::Merging, false));
        assert!(!can_withdraw(false, ChangeState::Merging, true));
        assert!(!can_withdraw(true, ChangeState::Merged, true));
    }
}
