//! 团队管理 › 用量 (docs/protocol.md "Team usage"): what AI members' runs cost this week or month
//! against the team's budget, the share a subscription covers, the cost per day stacked by member,
//! where it went (each CLI, by subscription or API key), and the table by AI member, by the person
//! who asked or by machine. 改预算 sits in each AI member's ⋯.

use chrono::{Datelike as _, TimeZone as _};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Hsla, IntoElement, ParentElement as _,
    SharedString, Styled, Window, div, prelude::FluentBuilder as _, relative,
};
use gpui_component::input::InputState;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};

use chat_core::proto::usage::{Spend, TeamUsage};

use super::{AdminView, SymSize, model, sym_icon};
use crate::{
    copy::{admin as m, fill},
    ui::{
        MemberAvatar, Sym,
        native::{
            Alert, AlertTone, Empty, NativeTextField, NativeType as _, PushSize, PushStyle,
            Segment, Segmented, TruncText, native_colors, panel_card_surface, progress,
            push_button,
            tokens::{avatar, height, layout, monitor as t, radius, space, text},
        },
    },
    views::settings::widgets::answer,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsageRange {
    #[default]
    Week,
    Month,
    LastMonth,
}

impl UsageRange {
    pub const ALL: [UsageRange; 3] = [UsageRange::Week, UsageRange::Month, UsageRange::LastMonth];

    fn label(self) -> &'static str {
        match self {
            UsageRange::Week => m::USAGE_RANGE_WEEK,
            UsageRange::Month => m::USAGE_RANGE_MONTH,
            UsageRange::LastMonth => m::USAGE_RANGE_LAST_MONTH,
        }
    }

    /// The range a number is compared with, in words: 上周, 上个月, 前一个月.
    pub fn previous_word(self) -> &'static str {
        match self {
            UsageRange::Week => m::PREV_WEEK,
            UsageRange::Month => m::PREV_MONTH,
            UsageRange::LastMonth => m::PREV_LAST_MONTH,
        }
    }

    /// [from, to) in local time: this week from Monday, this month, or last month.
    pub fn span(self, now: chrono::DateTime<chrono::Local>) -> (u64, u64) {
        let day = |d: chrono::NaiveDate| {
            chrono::Local
                .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default())
                .earliest()
                .map(|t| t.timestamp_millis().max(0) as u64)
                .unwrap_or(0)
        };
        let today = now.date_naive();
        match self {
            UsageRange::Week => {
                let monday =
                    today - chrono::Days::new(today.weekday().num_days_from_monday() as u64);
                (day(monday), day(monday + chrono::Days::new(7)))
            }
            UsageRange::Month | UsageRange::LastMonth => {
                let first = today.with_day(1).unwrap_or(today);
                let (start, end) = if self == UsageRange::Month {
                    (first, first + chrono::Months::new(1))
                } else {
                    (first - chrono::Months::new(1), first)
                };
                (day(start), day(end))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UsageTab {
    #[default]
    Bots,
    People,
    Machines,
}

#[derive(Default)]
pub struct Usage {
    pub data: Option<TeamUsage>,
    pub range: UsageRange,
    pub tab: UsageTab,
    pub loading: bool,
    pub error: Option<String>,
    /// 改预算 for this AI member.
    pub budget_for: Option<String>,
    /// The member whose budget the field was filled with (it fills once each time it opens).
    budget_filled: Option<String>,
    budget: Option<Entity<InputState>>,
    pub budget_error: Option<String>,
    saving: bool,
}

impl Usage {
    pub(super) fn ensure_budget(&mut self, window: &mut Window, cx: &mut Context<AdminView>) {
        if self.budget.is_none() {
            self.budget =
                Some(cx.new(|cx| {
                    InputState::new(window, cx).placeholder(m::USAGE_BUDGET_PLACEHOLDER)
                }));
        }
    }

    #[cfg(test)]
    pub(super) fn has_input(&self) -> bool {
        self.budget.is_some()
    }
}

fn usd(x: f64) -> String {
    if x >= 100. {
        format!("${}", x.round() as u64)
    } else {
        format!("${x:.2}")
    }
}

/// A KPI card of 用量 and 总览: label with icon, the figure, a foot line and an optional bar.
pub(super) fn kpi_card(
    label: &'static str,
    icon: Sym,
    value: String,
    foot: String,
    bar: Option<f32>,
    cx: &gpui::App,
) -> gpui::Div {
    let k = native_colors(cx);
    panel_card_surface(cx)
        .flex_1()
        .min_w(gpui::Pixels::ZERO)
        .p(space::S16)
        .flex()
        .flex_col()
        .gap(space::S4)
        .child(
            div()
                .flex()
                .items_center()
                .gap(space::S6)
                .n_headline()
                .text_color(k.secondary)
                .child(crate::ui::icons::sym(
                    icon,
                    crate::ui::sf_symbols::SymSize::INLINE,
                    k.secondary,
                ))
                .child(label),
        )
        .child(
            div()
                .n_style(text::KPI)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .n_figures()
                .child(value),
        )
        .child(
            TruncText::new(foot)
                .n_footnote()
                .n_figures()
                .text_color(k.secondary),
        )
        .children(bar.map(|b| div().mt(space::S8).child(progress(b, cx))))
}

/// A CLI as people know it, from a runtime name.
fn cli_word(runtime: &str) -> String {
    match runtime {
        "claude" => "Claude Code".into(),
        "codex" => "Codex".into(),
        r => r.to_string(),
    }
}

/// The names of the models an AI member used (`BotSpend::models`), from the usage's model list.
pub fn model_names(u: &TeamUsage, member_id: &str) -> Vec<String> {
    u.bots
        .iter()
        .find(|b| b.member_id == member_id)
        .map(|b| {
            b.models
                .iter()
                .map(|id| {
                    u.models
                        .iter()
                        .find(|x| &x.model == id)
                        .map(|x| x.name.clone())
                        .unwrap_or_else(|| id.clone())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A cost, with ≈ when part of it is estimated from tokens (`Spend::estimated_usd`).
fn usd_of(s: &Spend) -> String {
    if s.estimated_usd.is_some_and(|e| e > 0.) {
        fill(m::USAGE_ESTIMATED, &[("cost", &usd(s.cost_usd))])
    } else {
        usd(s.cost_usd)
    }
}

/// The editor's text as cents: whole dollars or dollars with up to two decimals, at most $1,000,000.
fn parse_budget(text: &str) -> Option<u64> {
    let (whole, frac) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || frac.len() > 2
        || !whole
            .chars()
            .chain(frac.chars())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let dollars: u64 = whole.parse().ok()?;
    let cents: u64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<2}").parse().ok()?
    };
    (dollars <= 1_000_000).then_some(dollars * 100 + cents)
}

/// A weekly budget as the editor shows it: whole dollars, or with cents when it has them.
fn budget_text(cents: u64) -> String {
    if cents.is_multiple_of(100) {
        (cents / 100).to_string()
    } else {
        format!("{:.2}", cents as f64 / 100.)
    }
}

fn cents(c: u64) -> String {
    format!("${}", (c as f64 / 100.).round() as u64)
}

/// The share of the spend that ran on a subscription login: a runtime's spend on a machine whose
/// CLI is signed in with a subscription.
pub fn included(u: &TeamUsage, method: &dyn Fn(&str, Option<&str>) -> Option<String>) -> f64 {
    u.runtimes
        .iter()
        .filter(|r| method(&r.runtime, r.machine_id.as_deref()).as_deref() == Some("subscription"))
        .map(|r| r.spend.cost_usd)
        // A float sum of nothing is -0.0, which prints as "$-0.00".
        .fold(0., |a, b| a + b)
}

impl AdminView {
    pub(super) fn fetch_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage.loading {
            return;
        }
        let (from, to) = self.usage.range.span(crate::selftest::clock::local_now());
        self.usage.loading = true;
        let range = self.usage.range;
        let reply = self.services.provider.team_usage(from, to);
        if self.fleet.monitors.is_empty() {
            self.fetch_fleet(cx);
        }
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.usage.loading = false;
                if this.usage.range != range {
                    return this.fetch_usage(cx);
                }
                match result {
                    Ok(u) => {
                        this.usage.data = Some(u);
                        this.usage.error = None;
                    }
                    Err(e) => {
                        this.usage.error =
                            Some(crate::views::settings::widgets::error_text(e).to_string())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn cli_method(&self, runtime: &str, machine: Option<&str>) -> Option<String> {
        let d = self.fleet.monitors.get(machine?)?;
        d.clis.iter().find(|c| c.runtime == runtime)?.method.clone()
    }

    fn save_budget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.usage.budget_for.clone() else {
            return;
        };
        self.usage.ensure_budget(window, cx);
        let Some(budget) = self.usage.budget.clone() else {
            return;
        };
        let text = budget
            .read(cx)
            .value()
            .trim()
            .trim_start_matches('$')
            .to_string();
        let cents = if text.is_empty() {
            None
        } else {
            match parse_budget(&text) {
                Some(c) => Some(c),
                None => {
                    self.usage.budget_error = Some(m::USAGE_BUDGET_INVALID.into());
                    cx.notify();
                    return;
                }
            }
        };
        self.usage.saving = true;
        let reply = self.services.provider.set_member_budget(&id, cents);
        budget.update(cx, |s, cx| s.set_value("", window, cx));
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.usage.saving = false;
                match result {
                    Ok(_) => {
                        this.usage.budget_for = None;
                        this.usage.budget_error = None;
                        this.fetch_usage(cx);
                    }
                    Err(e) => {
                        this.usage.budget_error =
                            Some(crate::views::settings::widgets::error_text(e).to_string())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn usage_range_control(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        Segmented::new(
            "usage-range",
            UsageRange::ALL.map(|r| Segment::Label(r.label().into())),
        )
        .selected(
            UsageRange::ALL
                .iter()
                .position(|r| *r == self.usage.range)
                .unwrap_or(0),
        )
        .on_change(move |ix, _, cx| {
            view.update(cx, |v, cx| {
                v.usage.range = UsageRange::ALL[ix.min(2)];
                v.usage.data = None;
                v.fetch_usage(cx);
            })
        })
        .into_any_element()
    }

    /// 改预算 opened for a member: the field starts with the current weekly budget in dollars,
    /// selected so it can be typed over at once; a member with no budget gets the placeholder.
    pub(super) fn sync_budget_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.usage.budget_filled == self.usage.budget_for {
            return;
        }
        // The budget comes with 用量: wait for it rather than fill the field empty.
        if self.usage.budget_for.is_some() && self.usage.data.is_none() && self.team.week.is_none()
        {
            return;
        }
        self.usage.budget_filled = self.usage.budget_for.clone();
        let Some(id) = self.usage.budget_for.clone() else {
            return;
        };
        let cents = self
            .usage
            .data
            .iter()
            .chain(self.team.week.iter())
            .find_map(|u| u.bots.iter().find(|b| b.member_id == id))
            .and_then(|b| b.budget_cents);
        let text = cents.map(budget_text).unwrap_or_default();
        self.usage.ensure_budget(window, cx);
        if let Some(budget) = &self.usage.budget {
            budget.update(cx, |field, cx| {
                field.set_value(text.clone(), window, cx);
                field.focus(window, cx);
                if !text.is_empty() {
                    field.select_all(window, cx);
                }
            });
        }
    }

    pub(super) fn usage_page(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(u) = self.usage.data.clone() else {
            return match &self.usage.error {
                Some(e) => Alert::new(Sym::Failed, m::USAGE_FAILED)
                    .on_surface()
                    .tone(AlertTone::Destructive)
                    .description(e.clone())
                    .action(Self::retry_action(
                        "usage-retry",
                        |v, cx| {
                            v.usage.error = None;
                            v.fetch_usage(cx);
                        },
                        cx,
                    ))
                    .into_any_element(),
                None => super::overview::page_skeleton(cx).into_any_element(),
            };
        };
        let week = self.usage.range == UsageRange::Week;
        // Budgets are weekly; a month compares with four and a bit of them.
        let budget_cents = u.team_budget_cents.map(|c| {
            if week {
                c
            } else {
                c * ((u.to - u.from) / 86_400_000) / 7
            }
        });
        let total = u.total.cost_usd;
        let inc = included(&u, &|r, mm| self.cli_method(r, mm));
        let per_topic = |s: &Spend| {
            if s.topics > 0 {
                s.cost_usd / s.topics as f64
            } else {
                0.
            }
        };
        let prev_per = if u.previous.topics > 0 {
            u.previous.cost_usd / u.previous.topics as f64
        } else {
            0.
        };
        let now_per = per_topic(&u.total);
        let kpis = div()
            .flex()
            .gap(space::S16)
            .child(kpi_card(
                match self.usage.range {
                    UsageRange::Week => m::USAGE_SPENT_WEEK,
                    UsageRange::Month => m::USAGE_SPENT_MONTH,
                    UsageRange::LastMonth => m::USAGE_SPENT_LAST_MONTH,
                },
                Sym::BarChart,
                usd(total),
                match budget_cents {
                    Some(b) if b > 0 => fill(
                        m::USAGE_BUDGET_USED,
                        &[
                            ("budget", &cents(b)),
                            (
                                "pct",
                                &((total * 100. / (b as f64 / 100.)).round() as u64).to_string(),
                            ),
                        ],
                    ),
                    _ => m::USAGE_NO_BUDGET.to_string(),
                },
                budget_cents
                    .filter(|b| *b > 0)
                    .map(|b| (total / (b as f64 / 100.)) as f32),
                cx,
            ))
            .child(kpi_card(
                m::USAGE_INCLUDED,
                Sym::Account,
                usd(inc),
                fill(
                    m::USAGE_INCLUDED_FOOT,
                    &[(
                        "pct",
                        &(if total > 0. {
                            (inc * 100. / total).round()
                        } else {
                            0.
                        } as u64)
                            .to_string(),
                    )],
                ),
                None,
                cx,
            ))
            .child(kpi_card(
                m::USAGE_EXTRA,
                Sym::Key,
                usd((total - inc).max(0.)),
                m::USAGE_EXTRA_FOOT.into(),
                None,
                cx,
            ))
            .child(kpi_card(
                m::USAGE_PER_TOPIC,
                Sym::Topic,
                usd(now_per),
                {
                    let prev = self.usage.range.previous_word();
                    if (now_per - prev_per).abs() < 0.005 {
                        fill(m::USAGE_PER_TOPIC_SAME, &[("prev", prev)])
                    } else if now_per < prev_per {
                        fill(
                            m::USAGE_PER_TOPIC_LESS,
                            &[("prev", prev), ("d", &usd(prev_per - now_per))],
                        )
                    } else {
                        fill(
                            m::USAGE_PER_TOPIC_MORE,
                            &[("prev", prev), ("d", &usd(now_per - prev_per))],
                        )
                    }
                },
                None,
                cx,
            ));
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(space::S16)
            .child(kpis)
            .child(
                div()
                    .flex()
                    .gap(space::S16)
                    .child(
                        div()
                            .flex_1()
                            .min_w(gpui::Pixels::ZERO)
                            .flex()
                            .child(self.daily_chart(&u, budget_cents, cx)),
                    )
                    .child(
                        div()
                            .w(relative(t::ATTENTION_SHARE))
                            .flex_none()
                            .flex()
                            .child(self.where_spent(&u, cx)),
                    ),
            )
            .child(self.usage_table(&u, window, cx))
            .into_any_element()
    }

    /// The colors of the stack: the three that cost most, then the rest.
    fn shades(&self, cx: &Context<Self>) -> [Hsla; 4] {
        let k = native_colors(cx);
        [
            k.label,
            k.label.opacity(0.62),
            k.label.opacity(0.40),
            // Even steps, so the two lightest can be told apart; the last still clears
            // 1.5:1 on the card in both themes.
            k.label.opacity(0.18),
        ]
    }

    fn daily_chart(
        &self,
        u: &TeamUsage,
        budget_cents: Option<u64>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let shades = self.shades(cx);
        let top: Vec<String> = u.bots.iter().take(3).map(|b| b.member_id.clone()).collect();
        let max = u
            .daily
            .iter()
            .map(|d| d.cost_usd)
            .fold(0., f64::max)
            .max(0.01)
            * 1.15;
        let days = u.daily.len().max(1);
        let today = crate::selftest::clock::local_now()
            .timestamp_millis()
            .max(0) as u64;
        let bars = u.daily.iter().map(|d| {
            let mut segs: Vec<(Hsla, f64)> = top
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    (
                        shades[i],
                        d.bots
                            .iter()
                            .filter(|b| &b.member_id == id)
                            .map(|b| b.cost_usd)
                            .sum(),
                    )
                })
                .collect();
            let rest: f64 = d
                .bots
                .iter()
                .filter(|b| !top.contains(&b.member_id))
                .map(|b| b.cost_usd)
                .sum();
            segs.push((shades[3], rest));
            let label = {
                let t = chrono::Local.timestamp_millis_opt(d.start as i64).single();
                if today >= d.start && today < d.start + 86_400_000 {
                    m::ACTIVITY_TODAY.to_string()
                } else if days <= 7 {
                    t.map(|t| crate::copy::weekday(t.weekday()).to_string())
                        .unwrap_or_default()
                } else {
                    // A month's bars are too narrow for every date: the 1st and every 5th.
                    t.filter(|t| t.day() == 1 || t.day() % 5 == 0)
                        .map(|t| t.day().to_string())
                        .unwrap_or_default()
                }
            };
            div()
                .flex_1()
                .min_w(gpui::Pixels::ZERO)
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .gap(space::S4)
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .items_center()
                        .when(days <= 7 && d.cost_usd > 0., |c| {
                            c.child(
                                // On the card's own fill: the budget rule runs behind
                                // the bars and never through a value.
                                div()
                                    .px(space::S2)
                                    .bg(k.sheet)
                                    .n_footnote()
                                    .n_figures()
                                    .text_color(k.secondary)
                                    .child(usd(d.cost_usd)),
                            )
                        })
                        .child(
                            div()
                                .w(relative(0.56))
                                .h(relative((d.cost_usd / max) as f32))
                                .flex()
                                .flex_col_reverse()
                                .rounded(radius::CHECKBOX)
                                .overflow_hidden()
                                .children(segs.into_iter().filter(|(_, v)| *v > 0.).map(
                                    |(c, v)| {
                                        div()
                                            .w_full()
                                            .h(relative((v / d.cost_usd.max(0.0001)) as f32))
                                            .bg(c)
                                    },
                                )),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .h(t::CHART_AXIS)
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .n_footnote()
                        .n_figures()
                        .text_color(k.secondary)
                        .child(label),
                )
        });
        // The budget per day, as a line across the bars. `budget_cents` is the budget of the
        // whole range, so a day's share divides by the range's days.
        let range_days = ((u.to.saturating_sub(u.from)) / 86_400_000).max(1) as f64;
        let per_day = budget_cents
            .filter(|b| *b > 0)
            .map(|b| b as f64 / 100. / range_days);
        let line = per_day.filter(|p| *p <= max).map(|per_day| {
            let frac = (1. - per_day / max).clamp(0., 1.) as f32;
            let line = div().absolute().left_0().right_0().top(relative(frac));
            // GPUI's Direct3D renderer draws nothing for a dashed border on a box
            // without a height (seen in the Windows screenshots): there the same
            // dashes are painted as quads across whatever width the chart has.
            if cfg!(target_os = "windows") {
                let ink = k.secondary;
                line.h(layout::BORDER).child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let (dash, gap) = layout::RULE_DASH;
                            let mut x = bounds.left();
                            while x < bounds.right() {
                                let width = dash.min(bounds.right() - x);
                                window.paint_quad(gpui::fill(
                                    gpui::Bounds::new(
                                        gpui::point(x, bounds.top()),
                                        gpui::size(width, layout::BORDER),
                                    ),
                                    ink,
                                ));
                                x += dash + gap;
                            }
                        },
                    )
                    .size_full(),
                )
            } else {
                line.border_t_1().border_dashed().border_color(k.secondary)
            }
        });
        // The rule lies over the bars' own area: the plot without its axis labels.
        let line = line.map(|l| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom(t::CHART_AXIS + space::S4)
                .child(l)
        });
        // The rule is named in the legend: two dashes and 每日预算 $30.
        let budget_legend =
            per_day.map(|p| {
                div()
                    .flex()
                    .items_center()
                    .gap(space::S6)
                    .n_footnote()
                    .n_figures()
                    .text_color(k.secondary)
                    .child(div().flex().gap(space::S2).children(
                        (0..2).map(|_| div().w(space::S4).h(layout::BORDER).bg(k.secondary)),
                    ))
                    .child(fill(
                        m::USAGE_BUDGET_LINE,
                        &[("budget", &cents((p * 100.).round() as u64))],
                    ))
            });
        let legend = top
            .iter()
            .enumerate()
            .map(|(i, id)| (shades[i], self.member_name(id)))
            .chain((u.bots.len() > 3).then(|| (shades[3], m::USAGE_OTHERS.to_string())))
            .map(|(c, n)| {
                div()
                    .flex()
                    .items_center()
                    .gap(space::S6)
                    .n_footnote()
                    .text_color(k.secondary)
                    .child(div().size(t::SWATCH).rounded(radius::CHECKBOX).bg(c))
                    .child(n)
            });
        panel_card_surface(cx)
            .flex_1()
            .p(space::S24)
            .flex()
            .flex_col()
            .gap(space::S16)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .child(
                        div()
                            .flex_1()
                            .n_title3()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(m::USAGE_DAILY),
                    )
                    .children(legend)
                    .children(budget_legend),
            )
            .child(
                // The plot grows with the card (it is as tall as 花在哪 beside it): no blank
                // band under the axis.
                div()
                    .relative()
                    .flex_1()
                    .min_h(height::LIST_ROW * 3.)
                    .flex()
                    .gap(space::S4)
                    .children(line)
                    .children(bars),
            )
            .into_any_element()
    }

    fn where_spent(&self, u: &TeamUsage, cx: &Context<Self>) -> AnyElement {
        let k = native_colors(cx);
        // (name, secondary label, cost, tokens, estimated cost, tokens with no price)
        let mut rows: Vec<(String, String, f64, u64, f64, u64)> = vec![];
        if !u.models.is_empty() {
            // One row per model; the CLIs it ran in as the second label.
            for x in &u.models {
                let via = x
                    .runtimes
                    .iter()
                    .map(|r| cli_word(r))
                    .collect::<Vec<_>>()
                    .join(" · ");
                rows.push((
                    x.name.clone(),
                    via,
                    x.spend.cost_usd,
                    x.spend.input_tokens + x.spend.output_tokens,
                    x.spend.estimated_usd.unwrap_or(0.),
                    x.spend.unpriced_tokens.unwrap_or(0),
                ));
            }
        } else {
            // An older server: one row per CLI and way of paying.
            for r in &u.runtimes {
                let kind = self
                    .fleet
                    .monitors
                    .get(r.machine_id.as_deref().unwrap_or_default())
                    .and_then(|d| {
                        d.clis
                            .iter()
                            .find(|c| c.runtime == r.runtime)
                            .map(|c| c.kind.clone())
                    })
                    .unwrap_or_else(|| r.runtime.clone());
                let name = model::cli_name(&kind, &r.runtime);
                let via = match self
                    .cli_method(&r.runtime, r.machine_id.as_deref())
                    .as_deref()
                {
                    Some("subscription") => m::USAGE_VIA_SUBSCRIPTION,
                    Some("api_key") => m::USAGE_VIA_KEY,
                    _ => "",
                }
                .to_string();
                let tokens = r.spend.input_tokens + r.spend.output_tokens;
                let est = r.spend.estimated_usd.unwrap_or(0.);
                match rows.iter_mut().find(|x| x.0 == name && x.1 == via) {
                    Some(x) => {
                        x.2 += r.spend.cost_usd;
                        x.3 += tokens;
                        x.4 += est;
                    }
                    None => rows.push((
                        name,
                        via,
                        r.spend.cost_usd,
                        tokens,
                        est,
                        r.spend.unpriced_tokens.unwrap_or(0),
                    )),
                }
            }
        }
        rows.sort_by(|a, b| b.2.total_cmp(&a.2));
        // Each bar is the model's share of the period: together they fill one track.
        let total = rows.iter().map(|r| r.2).sum::<f64>().max(0.01);
        let any_estimate = rows.iter().any(|r| r.4 > 0.);
        let unpriced: u64 = rows.iter().map(|r| r.5).sum();
        panel_card_surface(cx)
            .flex_1()
            // The notes wrap inside the card; a long one never widens it past the page.
            .min_w(gpui::Pixels::ZERO)
            .p(space::S24)
            .flex()
            .flex_col()
            .gap(space::S12)
            .child(
                div()
                    .n_title3()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(m::USAGE_WHERE),
            )
            .when(rows.is_empty(), |d| {
                d.child(div().n_body().text_color(k.secondary).child(m::USAGE_EMPTY))
            })
            .children(
                rows.into_iter()
                    .map(|(name, via, cost, tokens, est, unknown)| {
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S6)
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(space::S8)
                                    .child(div().n_headline().child(name))
                                    .child(div().n_footnote().text_color(k.secondary).child(via))
                                    .child(div().flex_1())
                                    .child(div().n_headline().n_figures().child(if est > 0. {
                                        fill(m::USAGE_ESTIMATED, &[("cost", &usd(cost))])
                                    } else if cost > 0. {
                                        usd(cost)
                                    } else if unknown > 0 {
                                        fill(
                                            m::USAGE_PRICE_UNKNOWN,
                                            &[("tokens", &model::count_short(unknown))],
                                        )
                                    } else {
                                        fill(
                                            m::USAGE_TOKENS_ONLY,
                                            &[("tokens", &model::count_short(tokens))],
                                        )
                                    })),
                            )
                            .child(progress((cost / total) as f32, cx))
                    }),
            )
            .when(any_estimate || unpriced > 0, |d| {
                d.child(
                    div()
                        .mt(space::S4)
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .n_footnote()
                        .text_color(k.secondary)
                        .when(any_estimate, |d| d.child(m::USAGE_ESTIMATE_NOTE))
                        .when(unpriced > 0, |d| {
                            d.child(fill(
                                m::USAGE_UNPRICED_NOTE,
                                &[("tokens", &model::count_short(unpriced))],
                            ))
                        }),
                )
            })
            .into_any_element()
    }

    fn usage_table(
        &self,
        u: &TeamUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let tab = self.usage.tab;
        let week = self.usage.range == UsageRange::Week;
        let range_days = (u.to.saturating_sub(u.from) / 86_400_000).max(1);
        let view = cx.entity();
        let tabs = Segmented::new(
            "usage-tab",
            [m::USAGE_BY_BOT, m::USAGE_BY_PERSON, m::USAGE_BY_MACHINE]
                .map(|l| Segment::Label(l.into())),
        )
        .selected(match tab {
            UsageTab::Bots => 0,
            UsageTab::People => 1,
            UsageTab::Machines => 2,
        })
        .on_change(move |ix, _, cx| {
            view.update(cx, |v, cx| {
                v.usage.tab = [UsageTab::Bots, UsageTab::People, UsageTab::Machines][ix.min(2)];
                cx.notify();
            })
        });
        let rows: Vec<(String, String, Spend, Option<u64>)> = match tab {
            UsageTab::Bots => u
                .bots
                .iter()
                .map(|b| {
                    (
                        b.member_id.clone(),
                        self.member_name(&b.member_id),
                        b.spend.clone(),
                        b.budget_cents,
                    )
                })
                .collect(),
            UsageTab::People => u
                .initiators
                .iter()
                .map(|b| {
                    (
                        b.member_id.clone(),
                        self.member_name(&b.member_id),
                        b.spend.clone(),
                        None,
                    )
                })
                .collect(),
            UsageTab::Machines => u
                .machines
                .iter()
                .map(|b| {
                    (
                        b.machine_id.clone(),
                        self.machine_name(&b.machine_id),
                        b.spend.clone(),
                        None,
                    )
                })
                .collect(),
        };
        let n = rows.len();
        let head_cell = |label: &'static str, w: Option<gpui::Pixels>, right: bool| {
            let c = div()
                .px(space::S12)
                .n_section()
                .text_color(k.secondary)
                .child(label);
            let c = match w {
                Some(w) => c.w(w).flex_none(),
                None => c.flex_1().min_w(gpui::Pixels::ZERO),
            };
            if right { c.text_right() } else { c }
        };
        let head = div()
            .h(height::TABLE_HEAD)
            .px(space::S4)
            .flex()
            .items_center()
            .bg(k.group)
            .border_b_1()
            .border_color(k.separator)
            .child(head_cell(
                if tab == UsageTab::Machines {
                    m::USAGE_COL_MACHINE
                } else {
                    m::USAGE_COL_WHO
                },
                None,
                false,
            ))
            .child(head_cell(m::USAGE_COL_COST, Some(t::COL_TOKENS), true))
            .when(tab == UsageTab::Bots, |d| {
                d.child(head_cell(
                    if week {
                        m::USAGE_COL_BUDGET
                    } else {
                        m::USAGE_COL_BUDGET_RANGE
                    },
                    Some(t::COL_BUDGET),
                    false,
                ))
            })
            .child(head_cell(m::USAGE_COL_TOPICS, Some(t::COL_COUNT), true))
            .child(head_cell(m::USAGE_COL_PER_TOPIC, Some(t::COL_CPU), true))
            .when(tab == UsageTab::Bots, |d| {
                d.child(div().w(height::LG).flex_none())
            });
        let body: Vec<AnyElement> = rows
            .into_iter()
            .enumerate()
            .map(|(i, (id, name, s, budget))| {
                let member = (tab != UsageTab::Machines)
                    .then(|| self.services.provider.member(&id))
                    .flatten();
                let per = if s.topics > 0 {
                    s.cost_usd / s.topics as f64
                } else {
                    0.
                };
                // Budgets are weekly; a month's spend is set against the budget of its days,
                // as the KPI card does.
                let budget = budget.map(|b: u64| if week { b } else { b * range_days / 7 });
                let pct = budget
                    .filter(|b| *b > 0)
                    .map(|b| s.cost_usd / (b as f64 / 100.));
                let (near, over) = (
                    pct.is_some_and(|p| (0.8..1.).contains(&p)),
                    pct.is_some_and(|p| p >= 1.),
                );
                let view = cx.entity();
                let (bid, bname) = (id.clone(), name.clone());
                let more = (tab == UsageTab::Bots).then(|| {
                    crate::views::settings::widgets::more_button(
                        SharedString::from(format!("usage-more-{id}")),
                        window,
                        cx,
                    )
                    .dropdown_menu(move |menu, _, _| {
                        let (v, id) = (view.clone(), bid.clone());
                        menu.item(PopupMenuItem::new(m::USAGE_EDIT_BUDGET).on_click(
                            move |_, _, cx| {
                                let id = id.clone();
                                v.update(cx, |v, cx| {
                                    v.usage.budget_for = Some(id);
                                    v.usage.budget_error = None;
                                    cx.notify();
                                })
                            },
                        ))
                    })
                });
                let _ = bname;
                div()
                    // Two lines and an h28 button: the control row (§2.7).
                    .min_h(height::TABLE_ROW_CONTROL)
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .n_body()
                    .n_figures()
                    .when(i + 1 < n, |d| d.border_b_1().border_color(k.separator))
                    .child(
                        div()
                            .flex_1()
                            .min_w(gpui::Pixels::ZERO)
                            .px(space::S12)
                            .flex()
                            .items_center()
                            .gap(space::S12)
                            .children(
                                member
                                    .as_ref()
                                    .map(|mm| MemberAvatar::new(Some(mm), avatar::SM)),
                            )
                            .child({
                                let models = if tab == UsageTab::Bots {
                                    model_names(u, &id)
                                } else {
                                    vec![]
                                };
                                div()
                                    .flex_1()
                                    .min_w(gpui::Pixels::ZERO)
                                    .flex()
                                    .flex_col()
                                    .child(TruncText::new(name).n_headline())
                                    .when(!models.is_empty(), |d| {
                                        d.child(
                                            TruncText::new(models.join(" · "))
                                                .n_footnote()
                                                .text_color(k.secondary),
                                        )
                                    })
                            }),
                    )
                    .child(
                        div()
                            .w(t::COL_TOKENS)
                            .flex_none()
                            .px(space::S12)
                            .text_right()
                            .n_headline()
                            .child(usd_of(&s)),
                    )
                    .when(tab == UsageTab::Bots, |d| {
                        d.child(
                            div()
                                .w(t::COL_BUDGET)
                                .flex_none()
                                .px(space::S12)
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                // One track length in every row, so the bars compare: the
                                // icon and the figures after it keep fixed slots. No budget,
                                // no track: an empty one would read as 0 % used.
                                .child(div().flex_1().children(pct.map(|p| progress(p as f32, cx))))
                                // The state is on an icon, never on the text's color
                                // (§1.3): amber when near the budget, red when at or over.
                                .child(
                                    div()
                                        .flex_none()
                                        .w(SymSize::INLINE_SMALL.slot_px())
                                        .flex()
                                        .justify_center()
                                        .when(near || over, |d| {
                                            d.child(sym_icon(
                                                Sym::Warning,
                                                SymSize::INLINE_SMALL,
                                                if over { k.red } else { k.amber },
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .w(t::COL_BUDGET_LABEL)
                                        .text_right()
                                        .whitespace_nowrap()
                                        .n_footnote()
                                        .n_figures()
                                        .text_color(if over { k.label } else { k.secondary })
                                        .when(over, |d| d.font_weight(crate::theme::MEDIUM_WEIGHT))
                                        .child(match (pct, budget) {
                                            (Some(p), Some(b)) => fill(
                                                m::USAGE_BUDGET_OF,
                                                &[
                                                    (
                                                        "pct",
                                                        &((p * 100.).round() as u64).to_string(),
                                                    ),
                                                    ("budget", &cents(b)),
                                                ],
                                            ),
                                            _ => m::NO_LIMIT.to_string(),
                                        }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .w(t::COL_COUNT)
                            .flex_none()
                            .px(space::S12)
                            .text_right()
                            .child(s.topics.to_string()),
                    )
                    .child(
                        div()
                            .w(t::COL_CPU)
                            .flex_none()
                            .px(space::S12)
                            .text_right()
                            .text_color(k.secondary)
                            .child(usd(per)),
                    )
                    .children(more.map(|b| {
                        div()
                            .w(height::LG)
                            .flex_none()
                            .flex()
                            .justify_center()
                            .child(b)
                    }))
                    .into_any_element()
            })
            .collect();
        let edit = self.usage.budget_for.clone().map(|id| {
            let (save, cancel) = (cx.entity(), cx.entity());
            panel_card_surface(cx)
                .p(space::S16)
                .flex()
                .flex_col()
                .gap(space::S8)
                .child(
                    // One row, one control height (h28): what is edited at the left, the
                    // number field (§2.8: 112 wide, `$` inside, right-aligned) and its two
                    // buttons at the right.
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(
                            div()
                                .flex_1()
                                .min_w(gpui::Pixels::ZERO)
                                .flex()
                                .items_baseline()
                                .gap(space::S8)
                                .child(div().flex_none().n_headline().child(fill(
                                    m::USAGE_BUDGET_TITLE,
                                    &[("name", &self.member_name(&id))],
                                )))
                                .child(
                                    TruncText::new(m::USAGE_BUDGET_NOTE)
                                        .n_footnote()
                                        .text_color(k.secondary),
                                ),
                        )
                        .children(self.usage.budget.as_ref().map(|budget| {
                            NativeTextField::new("usage-budget", budget)
                                .size(crate::ui::native::FieldSize::Small)
                                .width(crate::ui::native::metrics::NUMBER_FIELD)
                                .align(gpui::TextAlign::Right)
                                .leading(
                                    div()
                                        .n_body()
                                        .text_color(k.secondary)
                                        .child(m::USAGE_BUDGET_UNIT),
                                )
                        }))
                        .child(
                            push_button(
                                "usage-budget-cancel",
                                m::CANCEL,
                                PushStyle::Outline,
                                PushSize::Small,
                                cx,
                            )
                            .on_click(move |_, _, cx| {
                                cancel.update(cx, |v, cx| {
                                    v.usage.budget_for = None;
                                    cx.notify();
                                })
                            }),
                        )
                        .child(
                            crate::ui::native::loading_push(
                                push_button(
                                    "usage-budget-save",
                                    m::USAGE_BUDGET_SAVE,
                                    PushStyle::Default,
                                    PushSize::Small,
                                    cx,
                                ),
                                self.usage.saving,
                                PushSize::Small,
                            )
                            .on_click(move |_, window, cx| {
                                save.update(cx, |v, cx| v.save_budget(window, cx))
                            }),
                        ),
                )
                .children(self.usage.budget_error.clone().map(|e| {
                    Alert::new(Sym::Failed, e)
                        .on_surface()
                        .tone(AlertTone::Destructive)
                }))
        });
        div()
            .flex()
            .flex_col()
            .gap(space::S12)
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(tabs)
                    .child(div().flex_1())
                    .when(tab == UsageTab::Bots, |d| {
                        d.child(div().n_footnote().text_color(k.secondary).child(if week {
                            m::USAGE_BUDGET_HINT
                        } else {
                            m::USAGE_BUDGET_HINT_PRORATED
                        }))
                    }),
            )
            .children(edit)
            .child(if body.is_empty() {
                Empty::new(Sym::BarChart, m::USAGE_EMPTY)
                    .dashed()
                    .into_any_element()
            } else {
                div()
                    .rounded(radius::CONTAINER)
                    .border_1()
                    .border_color(k.separator)
                    .bg(k.admin_panel())
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .child(head)
                    .children(body)
                    .into_any_element()
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_start_on_monday_and_the_first_of_the_month() {
        let now = chrono::Local
            .with_ymd_and_hms(2026, 11, 12, 15, 0, 0)
            .unwrap();
        let (from, to) = UsageRange::Week.span(now);
        let f = chrono::Local.timestamp_millis_opt(from as i64).unwrap();
        assert_eq!(
            (f.month(), f.day(), f.weekday()),
            (11, 9, chrono::Weekday::Mon)
        );
        assert_eq!(to - from, 7 * 86_400_000);
        let (from, _) = UsageRange::LastMonth.span(now);
        let f = chrono::Local.timestamp_millis_opt(from as i64).unwrap();
        assert_eq!((f.month(), f.day()), (10, 1));
    }

    #[test]
    fn subscription_share_follows_each_machines_login() {
        use chat_core::proto::usage::RuntimeSpend;
        let spend = |c: f64| Spend {
            cost_usd: c,
            ..Default::default()
        };
        let u = TeamUsage {
            runtimes: vec![
                RuntimeSpend {
                    runtime: "claude".into(),
                    machine_id: Some("m1".into()),
                    spend: spend(10.),
                },
                RuntimeSpend {
                    runtime: "claude".into(),
                    machine_id: Some("m2".into()),
                    spend: spend(4.),
                },
            ],
            ..Default::default()
        };
        let method =
            |_: &str, m: Option<&str>| (m == Some("m1")).then(|| "subscription".to_string());
        assert_eq!(included(&u, &method), 10.);
    }

    #[test]
    fn an_ai_members_models_read_by_name() {
        use chat_core::proto::usage::{BotSpend, ModelSpend};
        let u = TeamUsage {
            bots: vec![BotSpend {
                member_id: "forge".into(),
                spend: Spend::default(),
                budget_cents: None,
                held_runs: None,
                models: vec!["claude-opus-5-5".into(), "mystery-1".into()],
            }],
            models: vec![ModelSpend {
                model: "claude-opus-5-5".into(),
                name: "Claude Opus 5.5".into(),
                runtimes: vec!["claude".into()],
                spend: Spend::default(),
            }],
            ..Default::default()
        };
        assert_eq!(model_names(&u, "forge"), ["Claude Opus 5.5", "mystery-1"]);
        assert!(model_names(&u, "scout").is_empty());
    }

    #[test]
    fn the_budget_field_shows_and_reads_dollars() {
        assert_eq!(budget_text(4_000), "40");
        assert_eq!(budget_text(40), "0.40");
        assert_eq!(parse_budget("40"), Some(4_000));
        assert_eq!(parse_budget("0.40"), Some(40));
        assert_eq!(parse_budget("12.5"), Some(1_250));
        assert_eq!(parse_budget(&budget_text(4_000)), Some(4_000));
        assert_eq!(parse_budget("1.234"), None);
        assert_eq!(parse_budget("-3"), None);
        assert_eq!(parse_budget("2000000"), None);
    }
}
