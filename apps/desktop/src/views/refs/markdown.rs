//! Parts of message bodies (REFS §A2.1): Markdown tables (cells and columns) and code fences
//! (`md:<index>`), and the shared table affordances that v1 card tables use too.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClipboardItem, Div, ElementId, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::{
    menu::{ContextMenuExt as _, PopupMenuItem},
    text::{MarkdownNode, MarkdownParseContext, MarkdownPlugin, markdown_ast},
};

use super::{
    PartTarget, RefIntent, RefSource, ask_about,
    parts::{self, BlockKind, TableData, TablePick},
};
use crate::{
    copy::refs as c,
    markdown::{MdBlock, top_level_blocks},
    theme::{self, Type as _, space},
};

/// The message a body belongs to, for references to its blocks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefsBody {
    pub group_id: String,
    pub topic_id: String,
    pub message_id: String,
    /// The `{source}` segment: the author's name.
    pub author: String,
    /// Blocks of the stored body before the shown one (1 when the quote lines of the
    /// message's own references were stripped), so `md:<n>` counts in the stored body.
    pub block_offset: usize,
}

impl RefsBody {
    fn source(&self) -> RefSource {
        RefSource::Message {
            group_id: self.group_id.clone(),
            topic_id: self.topic_id.clone(),
            message_id: self.message_id.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Table affordances (v1 card tables and Markdown tables)
// ---------------------------------------------------------------------------------------

/// Width of the slot at the end of a row that holds 问这里: the button (about 91 at the
/// small size) and the 4 after it.
pub const ROW_BUTTON_SLOT: f32 = 96.;

/// The gap between a row's name and its 问这里 (Refs.dc.html).
const NAME_GAP: f32 = 10.;
/// The width of the 问这里 button (icon, label and padding at the small size).
const ASK_PILL: f32 = 92.;
/// The room a table with references adds to its first column, so 问这里 fits after a
/// row's name.
pub const NAME_ROOM: f32 = NAME_GAP + ASK_PILL;

thread_local! {
    /// The first column's inner width of each table at its last paint, by table prefix.
    static FIRST_COL: std::cell::RefCell<std::collections::HashMap<String, f32>> =
        std::cell::RefCell::default();
}

/// The references of one table: `target` builds the reference of a cell, row or column.
#[derive(Clone)]
pub struct TableRefs {
    /// Unique among the visible tables.
    pub prefix: String,
    pub target: Rc<dyn Fn(TablePick) -> Option<PartTarget>>,
}

impl TableRefs {
    /// The element id of a cell (also its keyboard part id).
    pub fn cell_id(&self, row: usize, col: usize) -> String {
        format!("{}-c{row}-{col}", self.prefix)
    }

    /// The keyboard part id of a whole row (REFS §A3: ⇧ + ← or →).
    pub fn row_id(&self, row: usize) -> String {
        format!("{}-r{row}", self.prefix)
    }

    /// The element id of a header cell: the whole column.
    pub fn header_id(&self, col: usize) -> String {
        format!("{}-h{col}", self.prefix)
    }

    /// The cell under the pointer in `row`, and whether its 问这里 shows.
    fn hovered_in(&self, row: usize, cx: &App) -> Option<(usize, bool)> {
        let h = cx.try_global::<super::HubGlobal>()?.0.read(cx);
        let row_prefix = format!("{}-c{row}-", self.prefix);
        let pick = |id: &str| id.strip_prefix(&row_prefix)?.parse::<usize>().ok();
        if let Some(col) = h.forced_hover.as_deref().and_then(pick) {
            return Some((col, true));
        }
        let (id, _) = h.hover.as_ref()?;
        let col = pick(id)?;
        Some((col, h.hover_shown(id)))
    }

    /// The row's look: the hover fill while one of its cells shows 问这里, and the focus
    /// ring while the keyboard part focus is on the whole row.
    pub fn row(&self, el: Div, row: usize, window: &Window, cx: &App) -> Div {
        let n = crate::ui::native::native_colors(cx);
        // §2.6: the row hover is muted at 50 %, as soon as the pointer is on the row.
        let hovered = self.hovered_in(row, cx).is_some();
        let focused = super::keyboard::part_focused(&self.row_id(row), window, cx);
        el.relative()
            .when(hovered, |el| el.bg(n.fill.opacity(0.5)))
            .when(focused, |el| {
                el.child(super::keyboard::ring(theme::radius::MARK, cx))
            })
    }

    /// True when 问这里 of a row sits right after its name (DESIGN.md: the row end is only
    /// for a name that leaves no room), so it covers none of the row's values. `inner` is the
    /// first column's width inside its padding; `None` takes the width the column had at its
    /// last paint ([`TableRefs::measure`]).
    pub fn beside(&self, name: &str, inner: Option<f32>, window: &Window) -> bool {
        let Some(inner) = inner.or_else(|| self.measured_first()) else {
            return false;
        };
        let style = window.text_style();
        let run = gpui::TextRun {
            len: name.len(),
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let w = window
            .text_system()
            .shape_line(
                gpui::SharedString::from(name.to_string()),
                theme::type_scale::SMALL.0,
                &[run],
                None,
            )
            .width;
        f32::from(w) + NAME_GAP + ASK_PILL <= inner
    }

    /// 问这里 after the row's name, for the hovered cell of `row` (see [`TableRefs::beside`]).
    /// Its holder has no height, so the row keeps its height when it shows. `gap`: the
    /// cell's own gap between its children, already between the name and the button.
    pub fn name_button(&self, row: usize, gap: f32, cx: &App) -> Option<AnyElement> {
        let Some((col, true)) = self.hovered_in(row, cx) else {
            return None;
        };
        let target = self.target.clone();
        let id = self.cell_id(row, col);
        Some(
            div()
                .flex_none()
                .ml(px((NAME_GAP - gap).max(0.)))
                .h(px(0.))
                .flex()
                .items_center()
                .child(super::affordance::inline_button_flat(
                    &id,
                    Rc::new(move |_: &App| {
                        target(TablePick::Cell { row, col }).unwrap_or_else(super::empty_target)
                    }),
                    cx,
                ))
                .into_any_element(),
        )
    }

    /// Records the first column's width at paint, for [`TableRefs::beside`] on a table
    /// whose first column grows. Put it in the first header cell; `pad` is its padding.
    pub fn measure(&self, pad: f32) -> AnyElement {
        let prefix = self.prefix.clone();
        gpui::canvas(
            move |bounds, _, _| {
                let w = f32::from(bounds.size.width) - 2. * pad;
                FIRST_COL.with(|m| m.borrow_mut().insert(prefix.clone(), w));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .left_0()
        .top_0()
        .size_full()
        .into_any_element()
    }

    /// The first column's width at its last paint ([`TableRefs::measure`]).
    pub fn measured_first(&self) -> Option<f32> {
        FIRST_COL.with(|m| m.borrow().get(&self.prefix).copied())
    }

    /// How many cells at the end of `row` make way while [`Self::row_end_over`] shows its
    /// button: whole cells, last first, until the button has room, so no value is left cut
    /// beside it. `trailing` is their widths from the row's end; `inset` the button's distance
    /// from that end.
    pub fn row_end_hides(
        &self,
        row: usize,
        trailing: impl IntoIterator<Item = f32>,
        inset: f32,
        cx: &App,
    ) -> usize {
        if !matches!(self.hovered_in(row, cx), Some((_, true))) {
            return 0;
        }
        let mut room = 0.;
        let mut cells = 0;
        for width in trailing {
            if room >= ROW_BUTTON_SLOT + inset {
                break;
            }
            room += width;
            cells += 1;
        }
        cells
    }

    /// [`Self::row_end`] floating over the row at the frame's right inset, for a name that
    /// leaves no room beside it: the last column reaches that inset at rest (§2.7), and the
    /// cells under the button make way while it shows ([`Self::row_end_hides`]). Put it in a
    /// row that is `relative`.
    pub fn row_end_over(&self, row: usize, cx: &App) -> AnyElement {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .right(space::S12)
            .flex()
            .child(self.row_end(row, cx))
            .into_any_element()
    }

    /// The slot at the end of a row: 问这里 for the hovered cell, at the row's right end
    /// and centered on its height (REFS §A3), however narrow the columns are.
    pub fn row_end(&self, row: usize, cx: &App) -> AnyElement {
        let slot = div()
            .ml_auto()
            .self_stretch()
            .w(px(ROW_BUTTON_SLOT))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .pr(space::S4);
        let Some((col, true)) = self.hovered_in(row, cx) else {
            return slot.into_any_element();
        };
        let target = self.target.clone();
        let id = self.cell_id(row, col);
        slot.child(super::affordance::inline_button(
            &id,
            Rc::new(move |_: &App| {
                target(TablePick::Cell { row, col }).unwrap_or_else(super::empty_target)
            }),
            cx,
        ))
        .into_any_element()
    }

    /// A cell: hover tracking, ⌥-click and the context menu.
    pub fn cell(&self, el: Div, row: usize, col: usize, window: &Window, cx: &App) -> AnyElement {
        let id = self.cell_id(row, col);
        self.interactive(el, id, TablePick::Cell { row, col }, window, cx)
    }

    /// A header cell: the whole column.
    pub fn header(&self, el: Div, col: usize, window: &Window, cx: &App) -> AnyElement {
        let id = self.header_id(col);
        self.interactive(el, id, TablePick::Column(col), window, cx)
    }

    fn interactive(
        &self,
        el: Div,
        id: String,
        pick: TablePick,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let k = theme::colors(cx);
        let hovered = super::affordance::hover_state(&id, cx).0;
        let alt = window.modifiers().alt;
        let flashing = !cx.reduce_motion()
            && cx
                .try_global::<super::HubGlobal>()
                .is_some_and(|h| h.0.read(cx).flash.is_some())
            && (self.target)(pick).is_some_and(|t| {
                cx.try_global::<super::HubGlobal>()
                    .is_some_and(|h| h.0.read(cx).flashing(&t.address()))
            });
        let (t1, t2, t3, t4) = (
            self.target.clone(),
            self.target.clone(),
            self.target.clone(),
            self.target.clone(),
        );
        let focused = super::keyboard::part_focused(&id, window, cx);
        el.id(ElementId::Name(id.clone().into()))
            .relative()
            .rounded(theme::radius::MARK)
            .when(focused, |el| {
                el.child(super::keyboard::ring(theme::radius::MARK, cx))
            })
            .when(flashing, |el| el.bg(k.sel))
            .when(hovered && alt && !flashing, |el| el.bg(k.hover))
            .on_hover(super::affordance::track_hover(id))
            .on_click(move |e, window, cx| {
                if e.modifiers().alt
                    && let Some(t) = t1(pick)
                {
                    cx.stop_propagation();
                    ask_about(t, RefIntent::Topic, window, cx);
                }
            })
            .context_menu(move |m, _, _| {
                let (a, b, d) = (t2.clone(), t3.clone(), t4.clone());
                m.item(
                    PopupMenuItem::new(c::ASK_IN_TOPIC).on_click(move |_, window, cx| {
                        if let Some(t) = a(pick) {
                            ask_about(t, RefIntent::Topic, window, cx)
                        }
                    }),
                )
                .item(
                    PopupMenuItem::new(c::ASK_ALONE).on_click(move |_, window, cx| {
                        if let Some(t) = b(pick) {
                            ask_about(t, RefIntent::SideChat, window, cx)
                        }
                    }),
                )
                .separator()
                .item(PopupMenuItem::new(c::COPY).on_click(move |_, _, cx| {
                    if let Some(t) = d(pick) {
                        let text = t
                            .value
                            .as_ref()
                            .and_then(|v| v.get("display").or_else(|| v.get("column")))
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }))
            })
            .into_any_element()
    }
}

// ---------------------------------------------------------------------------------------
// Markdown tables
// ---------------------------------------------------------------------------------------

/// Draws the tables of a body natively with cell and column references. Added to a body's
/// `TextView` only when the server takes references and the message has an id.
pub struct TablePlugin {
    pub body: RefsBody,
    /// The top-level blocks of the rendered source (to find `md:<index>`).
    pub blocks: std::sync::Arc<[(MdBlock, std::ops::Range<usize>)]>,
}

impl TablePlugin {
    pub fn new(body: RefsBody, source: &str) -> Self {
        TablePlugin {
            body,
            blocks: std::sync::Arc::from(top_level_blocks(source)),
        }
    }

    pub fn with_blocks(
        body: RefsBody,
        blocks: std::sync::Arc<[(MdBlock, std::ops::Range<usize>)]>,
    ) -> Self {
        TablePlugin { body, blocks }
    }
}

struct TableNode {
    index: usize,
    /// More than one table in the body: the block is named 表格.
    named: bool,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    right: Vec<bool>,
    body: RefsBody,
}

fn plain(node: &markdown_ast::Node) -> String {
    node.to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl MarkdownPlugin for TablePlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "ref-table"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Table(table) = node else {
            return None;
        };
        let at = cx.offset() + node.position()?.start.offset;
        let index = self.blocks.iter().position(|(k, r)| {
            *k == MdBlock::Table && r.start <= at && at < r.end.max(r.start + 1)
        })?;
        let mut rows: Vec<Vec<String>> = table
            .children
            .iter()
            .map(|row| match row {
                markdown_ast::Node::TableRow(r) => r.children.iter().map(plain).collect(),
                _ => Vec::new(),
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let columns = rows.remove(0);
        let right = table
            .align
            .iter()
            .map(|a| matches!(a, markdown::mdast::AlignKind::Right))
            .collect();
        let named = self
            .blocks
            .iter()
            .filter(|(k, _)| *k == MdBlock::Table)
            .count()
            > 1;
        let text = std::iter::once(columns.join("\t"))
            .chain(rows.iter().map(|r| r.join("\t")))
            .collect::<Vec<_>>()
            .join("\n");
        Some(
            MarkdownNode::new(
                "ref-table",
                TableNode {
                    index,
                    named,
                    columns,
                    rows,
                    right,
                    body: self.body.clone(),
                },
            )
            .text(text),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(t) = node.data::<TableNode>() else {
            return div().into_any_element();
        };
        let block_id = format!("md:{}", t.index + t.body.block_offset);
        let refs = {
            let (columns, rows, body) = (t.columns.clone(), t.rows.clone(), t.body.clone());
            let block_id = block_id.clone();
            let named = t.named;
            TableRefs {
                prefix: format!("{}-{}", t.body.message_id, block_id),
                target: Rc::new(move |pick| {
                    let data = TableData {
                        columns: &columns,
                        rows: &rows,
                        row_keys: None,
                    };
                    let name = parts::block_name(None, BlockKind::Table, if named { 2 } else { 1 });
                    parts::table(&data, pick).map(|p| {
                        p.target(
                            body.source(),
                            &body.author,
                            block_id.clone(),
                            name.as_deref(),
                            None,
                        )
                    })
                }),
            }
        };
        table(
            &refs.prefix.clone(),
            &t.columns,
            &t.rows,
            &t.right,
            Some(&refs),
            window,
            cx,
        )
    }
}

/// The length of a column's longest cell, in Latin letters (a CJK character is 1.8).
fn column_length(columns: &[String], rows: &[Vec<String>], col: usize) -> f32 {
    std::iter::once(columns.get(col).map(String::as_str).unwrap_or(""))
        .chain(
            rows.iter()
                .map(|r| r.get(col).map(String::as_str).unwrap_or("")),
        )
        .map(|s| {
            s.chars()
                .map(|ch| if ch.is_ascii() { 1.0 } else { 1.8 })
                .sum::<f32>()
        })
        .fold(0.0_f32, f32::max)
}

/// Column width from its longest cell, in points.
fn column_width(columns: &[String], rows: &[Vec<String>], col: usize) -> f32 {
    (column_length(columns, rows, col) * 7.0 + 24.0).clamp(64.0, 280.0)
}

/// The column that takes a table's free width: the text column with the longest content,
/// the first of equals; with only number columns, the first.
fn growing_column(columns: &[String], rows: &[Vec<String>], right: &[bool]) -> usize {
    (0..columns.len())
        .filter(|i| !right.get(*i).copied().unwrap_or(false))
        .rev()
        .max_by(|a, b| {
            column_length(columns, rows, *a).total_cmp(&column_length(columns, rows, *b))
        })
        .unwrap_or(0)
}

/// A table (§2.7): a frame (radius 10, 1 px border), a header row h40 on the muted fill
/// (12 medium muted, compact in a thread), rows h40 with a line between them, cells px 12
/// (16 at the frame's edges). The text column with the longest content takes the free
/// width, so the columns fill the frame; number columns keep the width of their longest
/// value and never truncate. A table wider than the frame scrolls sideways inside it.
pub fn table(
    key: &str,
    columns: &[String],
    rows: &[Vec<String>],
    right: &[bool],
    refs: Option<&TableRefs>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let n = crate::ui::native::native_colors(cx);
    let mut widths: Vec<f32> = (0..columns.len())
        .map(|i| column_width(columns, rows, i))
        .collect();
    if refs.is_some()
        && let Some(w) = widths.first_mut()
    {
        *w += NAME_ROOM;
    }
    let last = columns.len().saturating_sub(1);
    let grow = growing_column(columns, rows, right);
    let cell = |text: String, i: usize, width: f32, right: bool| -> Div {
        div()
            .when(i == grow, |d| d.flex_1().min_w(px(width)))
            .when(i != grow, |d| d.w(px(width)).flex_none())
            .h_full()
            .px(space::S12)
            .when(i == 0, |d| d.pl(space::S16))
            .when(i == last, |d| d.pr(space::S16))
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .when(right, |d| d.justify_end())
            .child(text)
    };
    let row_h = crate::ui::native::tokens::height::TABLE_ROW_COMPACT;
    // The header's muted fill is a layer of the frame (below), not of this row: the row
    // scrolls sideways with the table, and a clip does not follow the frame's radius.
    let mut header = div()
        .h(row_h)
        .flex()
        .items_center()
        .border_b_1()
        .border_color(n.separator)
        .t_meta_medium()
        .text_color(n.secondary);
    for (i, (name, w)) in columns.iter().zip(&widths).enumerate() {
        let el = cell(name.clone(), i, *w, right.get(i).copied().unwrap_or(false));
        header = header.child(match refs {
            Some(r) => r.header(el, i, window, cx),
            None => el.into_any_element(),
        });
    }
    let frame_radius = crate::ui::native::tokens::radius::CONTAINER;
    // The frame's radius less its 1 px border: what a fill inside it rounds to.
    let inner_radius = frame_radius - px(1.);
    let count = rows.len();
    let body = rows.iter().enumerate().map(|(ri, row)| {
        let mut line = div()
            .h(row_h)
            .flex()
            .items_center()
            .when(ri + 1 < count, |d| d.border_b_1().border_color(n.separator))
            // The last row's hover fill follows the frame's bottom corners.
            .when(ri + 1 == count, |d| d.rounded_b(inner_radius))
            .t_small()
            .tnum()
            .text_color(n.label);
        if let Some(r) = refs {
            line = r.row(line, ri, window, cx);
        }
        // 问这里 after the row's name when the first column holds both (Refs.dc.html).
        let name = row.first().cloned().unwrap_or_default();
        let beside = refs.is_some_and(|r| {
            let inner = widths
                .first()
                .map(|w| w - f32::from(space::S16) - f32::from(space::S12));
            !right.first().copied().unwrap_or(false) && r.beside(&name, inner, window)
        });
        let hides = refs.filter(|_| !beside).map_or(0, |r| {
            let trailing = widths.iter().skip(1).rev().copied();
            r.row_end_hides(ri, trailing, f32::from(space::S12), cx)
        });
        for (ci, w) in widths.iter().enumerate() {
            let mut el = cell(
                row.get(ci).cloned().unwrap_or_default(),
                ci,
                *w,
                right.get(ci).copied().unwrap_or(false),
            )
            .when(ci + hides >= widths.len(), |d| d.opacity(0.));
            if ci == 0 && beside {
                el = el.children(refs.and_then(|r| r.name_button(ri, 0., cx)));
            }
            line = line.child(match refs {
                Some(r) => r.cell(el, ri, ci, window, cx),
                None => el.into_any_element(),
            });
        }
        if let Some(r) = refs.filter(|_| !beside) {
            line = line.child(r.row_end_over(ri, cx));
        }
        line
    });
    div()
        .w_full()
        .my(space::S4)
        .relative()
        .rounded(frame_radius)
        .border_1()
        .border_color(n.separator)
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(row_h)
                .rounded_t(inner_radius)
                .bg(n.fill),
        )
        .child(
            div()
                .id(ElementId::Name(format!("{key}-scroll").into()))
                .w_full()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(
                    div()
                        .min_w(gpui::relative(1.))
                        .flex()
                        .flex_col()
                        .child(header)
                        .children(body),
                ),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------------------
// Code fences
// ---------------------------------------------------------------------------------------

/// The reference to a whole code fence of a body: the fence whose code is `code` (the first
/// such fence), as `md:<index>`.
pub fn code_target(body: &RefsBody, source: &str, code: &str) -> Option<PartTarget> {
    let blocks = top_level_blocks(source);
    let codes: Vec<usize> = blocks
        .iter()
        .enumerate()
        .filter(|(_, (k, _))| *k == MdBlock::Code)
        .map(|(i, _)| i)
        .collect();
    let want = code.trim_end();
    let index = codes.iter().copied().find(|i| {
        let r = &blocks[*i].1;
        source.get(r.clone()).is_some_and(|s| s.contains(want))
    })?;
    let name = parts::block_name(None, BlockKind::Code, codes.len());
    Some(parts::whole(code).target(
        body.source(),
        &body.author,
        format!("md:{}", index + body.block_offset),
        name.as_deref().or(Some(c::BLOCK_CODE)),
        None,
    ))
}
