//! Markdown rendering for message bodies.
//!
//! One place configures gpui-component's `TextView` for chat: selectable
//! text, a copy button on every code block, and links that open in the
//! browser only for safe schemes, `@name` as a mention pill, and code fences
//! read the way Slack reads them, and Chinese `**结论：**正文` in bold (see
//! [`source::fix_cjk_strong`]). Views call [`message_body`]; they never
//! build a `TextView` for message text themselves. A Markdown 产出 renders
//! through [`document_body_marked`]. Code fences show their language and are
//! highlighted ([`code`]); in the timeline a long one is folded ([`fold`]).

mod code;
pub mod fold;
mod source;

use std::hash::{Hash, Hasher};

use gpui::{
    App, ElementId, Entity, InteractiveElement as _, IntoElement, Overflow, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled as _, WhiteSpace,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    clipboard::Clipboard,
    text::{
        InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
        MarkdownPlugin, TextView, TextViewState, TextViewStyle, markdown_ast,
    },
};

pub use source::MentionTarget;
// --- inc-refs: the Markdown block counter (REFS §A2.1) ---
pub use source::{MdBlock, mark_query, top_level_blocks};
// --- end inc-refs ---
pub use source::normalize_fences;
use source::{
    AFTER_MARK, EDITED_SCHEME, MENTION_ME_SCHEME, MENTION_SCHEME, append_edited_mark,
    fix_cjk_strong, link_mentions,
};

use crate::{copy::timeline as t, theme};

/// URL schemes a link in a message may open. Anything else (file:, javascript:,
/// custom app schemes) is not opened.
const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto"];

/// The URL to open for a link in a message, or `None` when the link must not
/// be opened.
pub fn safe_link(url: &str) -> Option<&str> {
    let url = url.trim();
    let (scheme, rest) = url.split_once(':')?;
    if rest.is_empty() {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    if !SAFE_SCHEMES.contains(&scheme.as_str()) {
        return None;
    }
    if scheme != "mailto" && !rest.starts_with("//") {
        return None;
    }
    // Control characters (and therefore newlines) never belong in a link.
    if url.chars().any(char::is_control) {
        return None;
    }
    Some(url)
}

/// `text` cut to at most `max_chars` characters, ending in `…` when cut.
///
/// The one truncation rule for text cut by length (placeholders, excerpts,
/// long logs): the ellipsis is U+2026 and gpui's `trim_before_affix` drops
/// trailing punctuation, opening brackets and a Latin word cut to under four
/// characters before it (DESIGN.md §15). Text cut to a width uses
/// `Type::one_line`, which runs the same rule on measured text.
pub fn clip(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        None => text.to_string(),
        Some((cut, _)) => format!("{}…", gpui::trim_before_affix(text, cut)),
    }
}

/// The members `@name` can mention in a body: `members`, with `me` marked.
pub fn mention_targets(members: &[crate::data::Member], me: Option<&str>) -> Vec<MentionTarget> {
    members
        .iter()
        .map(|m| MentionTarget {
            name: m.name.clone(),
            id: m.id.clone(),
            me: Some(m.id.as_str()) == me,
        })
        .collect()
}

/// A selectable Markdown view of one message body. `id` must be stable for
/// the message (its parsed state is kept under it while the row is visible).
/// `@name` of a member in `mentions` renders as a mention pill.
pub fn message_body(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
) -> TextView {
    message_body_marked(id, text, mentions, false, None).0
}

/// [`message_body`] with the `（已编辑）` mark at the end of the last line
/// when `edited`. The flag says whether the mark went inline; when it is
/// `false` for an edited body (it ends in a code block or a table) the
/// caller draws the mark on its own line.
pub fn message_body_marked(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<&DiagramContext>,
) -> (TextView, bool) {
    message_body_refs(id, text, mentions, edited, diagrams, None)
}

/// Memoized Markdown preprocessing and block-index scan for message bodies, so
/// timeline scroll frames reuse the exact `SharedString` and `MdBlock` spans
/// without re-scanning strings or re-running `markdown::to_mdast`.
#[derive(Hash, PartialEq, Eq)]
struct PrepKey {
    text: SharedString,
    mentions_hash: u64,
    edited: bool,
    streaming: bool,
}

type MdBlockRanges = std::sync::Arc<[(MdBlock, std::ops::Range<usize>)]>;

struct PreparedBody {
    source: SharedString,
    inline: bool,
    has_mentions: bool,
    has_code_hint: bool,
    has_pipes: bool,
    diagram_fences: std::sync::Arc<[usize]>,
    blocks: std::cell::OnceCell<MdBlockRanges>,
}

impl PreparedBody {
    fn blocks(&self) -> &MdBlockRanges {
        self.blocks
            .get_or_init(|| std::sync::Arc::from(top_level_blocks(&self.source)))
    }
}

#[derive(Default)]
struct BodyCache {
    /// Two-generation 512-entry LRU for finished messages (no sudden `clear()` cliff).
    cur: std::collections::HashMap<PrepKey, std::rc::Rc<PreparedBody>>,
    prev: std::collections::HashMap<PrepKey, std::rc::Rc<PreparedBody>>,
    /// Separate small ring for streaming bodies so token bursts never evict finished rows.
    stream: std::collections::VecDeque<(PrepKey, std::rc::Rc<PreparedBody>)>,
}

fn prepare_body(
    text: SharedString,
    mentions: &[MentionTarget],
    edited: bool,
    streaming: bool,
) -> std::rc::Rc<PreparedBody> {
    const GEN_CAP: usize = 512;
    const STREAM_CAP: usize = 16;
    thread_local! {
        static CACHE: std::cell::RefCell<BodyCache> = std::cell::RefCell::new(BodyCache::default());
    }
    let mentions_hash = if text.contains('@') && !mentions.is_empty() {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for m in mentions {
            m.name.hash(&mut h);
            m.id.hash(&mut h);
            m.me.hash(&mut h);
        }
        h.finish()
    } else {
        0
    };
    let key = PrepKey {
        text,
        mentions_hash,
        edited,
        streaming,
    };
    let cached = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if streaming {
            return c
                .stream
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone());
        }
        if let Some(hit) = c.cur.get(&key).cloned() {
            return Some(hit);
        }
        if let Some((k, hit)) = c.prev.remove_entry(&key) {
            if c.cur.len() >= GEN_CAP {
                c.prev = std::mem::replace(
                    &mut c.cur,
                    std::collections::HashMap::with_capacity(GEN_CAP),
                );
            }
            c.cur.insert(k, hit.clone());
            return Some(hit);
        }
        None
    });
    if let Some(hit) = cached {
        return hit;
    }
    let raw = link_mentions(&fix_cjk_strong(&normalize_fences(&key.text)), mentions);
    let marked = edited
        .then(|| append_edited_mark(&raw, t::EDITED))
        .flatten();
    let inline = marked.is_some();
    let source = SharedString::from(marked.unwrap_or(raw));
    let has_mentions = source.contains(MENTION_SCHEME) || source.contains(MENTION_ME_SCHEME);
    let has_code_hint = source.contains("```")
        || source.contains("~~~")
        || source.starts_with("    ")
        || source.starts_with('\t')
        || source.contains("\n    ")
        || source.contains("\n\t");
    let has_pipes = source.contains('|');
    let diagram_fences = std::sync::Arc::from(crate::diagrams::diagram_fences(&source, streaming));
    let prepared = std::rc::Rc::new(PreparedBody {
        source,
        inline,
        has_mentions,
        has_code_hint,
        has_pipes,
        diagram_fences,
        blocks: std::cell::OnceCell::new(),
    });
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if streaming {
            if c.stream.len() >= STREAM_CAP {
                c.stream.pop_front();
            }
            c.stream.push_back((key, prepared.clone()));
        } else {
            if c.cur.len() >= GEN_CAP {
                c.prev = std::mem::replace(
                    &mut c.cur,
                    std::collections::HashMap::with_capacity(GEN_CAP),
                );
            }
            c.cur.insert(key, prepared.clone());
        }
    });
    prepared
}

fn base_extensions(has_mentions: bool, inline_edited: bool) -> MarkdownExtensions {
    use std::sync::OnceLock;
    static MENTION_ONLY: OnceLock<MarkdownExtensions> = OnceLock::new();
    static EDITED_ONLY: OnceLock<MarkdownExtensions> = OnceLock::new();
    static BOTH: OnceLock<MarkdownExtensions> = OnceLock::new();
    match (has_mentions, inline_edited) {
        (false, false) => MarkdownExtensions::default(),
        (true, false) => MENTION_ONLY
            .get_or_init(|| MarkdownExtensions::default().plugin(MentionPlugin))
            .clone(),
        (false, true) => EDITED_ONLY
            .get_or_init(|| MarkdownExtensions::default().plugin(EditedPlugin))
            .clone(),
        (true, true) => BOTH
            .get_or_init(|| {
                MarkdownExtensions::default()
                    .plugin(MentionPlugin)
                    .plugin(EditedPlugin)
            })
            .clone(),
    }
}

fn shared_body_style() -> TextViewStyle {
    static STYLE: std::sync::OnceLock<TextViewStyle> = std::sync::OnceLock::new();
    STYLE.get_or_init(body_style).clone()
}

/// [`message_body_marked`] whose tables and code fences can be referenced (引用提问): `refs`
/// names the message. Without it, or when the server does not take references, the body
/// renders as before.
pub fn message_body_refs(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<&DiagramContext>,
    refs: Option<&crate::views::refs::markdown::RefsBody>,
) -> (TextView, bool) {
    message_body_found(id, text, mentions, edited, diagrams, refs, Vec::new())
}

/// The ⌘F matches inside one code fence of a body: the fence's code and, as byte ranges
/// of that code, what to fill and with which color.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeMark {
    pub code: String,
    pub spans: Vec<(std::ops::Range<usize>, gpui::Hsla)>,
}

/// [`message_body_refs`] with the ⌘F matches inside its code fences filled.
pub fn message_body_found(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<&DiagramContext>,
    refs: Option<&crate::views::refs::markdown::RefsBody>,
    code_marks: Vec<CodeMark>,
) -> (TextView, bool) {
    let id = id.into();
    build_message_body(
        text.into(),
        mentions,
        edited,
        diagrams.map(diagrams_of),
        refs,
        code_folds_of(diagrams),
        code_marks,
        |source| TextView::markdown(id, source.clone()).selectable(true),
    )
}

/// The 产出 version a Markdown document is, and which of its parts a body is
/// (a document is drawn as one body per heading).
#[derive(Clone, Debug, Hash)]
pub struct DocContext {
    pub artifact_id: String,
    pub version: u32,
    pub part: usize,
}

/// A selectable Markdown view of one part of a Markdown 产出: like a message
/// body, and its ```mermaid fences are drawn as diagrams (at most
/// [`crate::diagrams::MAX_PER_MESSAGE`] per part). Nothing in a document is
/// folded: the reader is where the whole text is read.
///
/// `code_marks` are the find bar's matches inside its code fences.
pub fn document_body_marked(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    doc: &DocContext,
    code_marks: Vec<CodeMark>,
) -> TextView {
    let id = id.into();
    build_message_body(
        text.into(),
        &[],
        false,
        Some(DiagramsOf {
            home: DiagramHome::Document(doc.clone()),
            streaming: false,
        }),
        None,
        CodeFolds::None,
        code_marks,
        |source| TextView::markdown(id, source.clone()).selectable(true),
    )
    .0
}

struct RetainedCardBody {
    state: Entity<TextViewState>,
    source: SharedString,
}

#[derive(Default)]
struct CardMarkdownCache {
    cur: std::collections::HashMap<ElementId, RetainedCardBody>,
    prev: std::collections::HashMap<ElementId, RetainedCardBody>,
}

impl gpui::Global for CardMarkdownCache {}

impl CardMarkdownCache {
    const GEN_CAP: usize = 128;

    fn get_or_promote(&mut self, key: &ElementId) -> Option<&mut RetainedCardBody> {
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

    fn insert(&mut self, key: ElementId, body: RetainedCardBody) {
        if self.cur.len() >= Self::GEN_CAP {
            self.prev = std::mem::replace(
                &mut self.cur,
                std::collections::HashMap::with_capacity(Self::GEN_CAP),
            );
        }
        self.cur.insert(key, body);
    }
}

fn card_body_state(id: ElementId, source: &SharedString, cx: &mut App) -> Entity<TextViewState> {
    use gpui::AppContext as _;
    if !cx.has_global::<CardMarkdownCache>() {
        cx.set_global(CardMarkdownCache::default());
    }
    let hit = {
        let cache = cx.global_mut::<CardMarkdownCache>();
        cache.get_or_promote(&id).map(|entry| {
            let same = (entry.source.as_ptr() == source.as_ptr()
                && entry.source.len() == source.len())
                || entry.source == *source;
            if !same {
                entry.source = source.clone();
            }
            (entry.state.clone(), same)
        })
    };
    if let Some((state, same)) = hit {
        if !same {
            state.update(cx, |s, cx| s.set_text(source.as_str(), cx));
        }
        return state;
    }
    let initial = source.clone();
    let state = cx.new(|cx| TextViewState::markdown(initial.as_str(), cx).selectable(true));
    cx.global_mut::<CardMarkdownCache>().insert(
        id,
        RetainedCardBody {
            state: state.clone(),
            source: source.clone(),
        },
    );
    state
}

#[cfg(test)]
pub fn cached_card_body_id(id: &ElementId, cx: &App) -> Option<gpui::EntityId> {
    let cache = cx.try_global::<CardMarkdownCache>()?;
    cache
        .cur
        .get(id)
        .or_else(|| cache.prev.get(id))
        .map(|b| b.state.entity_id())
}

#[cfg(test)]
pub fn cached_card_body_source(id: &ElementId, cx: &App) -> Option<SharedString> {
    let cache = cx.try_global::<CardMarkdownCache>()?;
    cache
        .cur
        .get(id)
        .or_else(|| cache.prev.get(id))
        .map(|b| b.source.clone())
}

/// Like [`message_body`], backed by an app-scoped bounded LRU of [`Entity<TextViewState>`]
/// so card Markdown blocks inside virtualized timeline rows retain their parsed AST and
/// syntax-highlighted code blocks when scrolled off-screen and back on-screen.
pub fn message_body_cached(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    cx: &mut App,
) -> TextView {
    let id = id.into();
    build_message_body(
        text.into(),
        mentions,
        false,
        None,
        None,
        CodeFolds::None,
        Vec::new(),
        |source| {
            let state = card_body_state(id, source, cx);
            TextView::new(&state).selectable(true)
        },
    )
    .0
}

/// Like [`message_body_refs`], backed by a caller-retained [`Entity<TextViewState>`]
/// so virtualized timeline rows keep their parsed Markdown AST, syntax-highlighted
/// code blocks, and measured block heights across scroll frames.
pub fn message_body_stateful(
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<&DiagramContext>,
    refs: Option<&crate::views::refs::markdown::RefsBody>,
    state_for_source: impl FnOnce(&SharedString) -> Entity<TextViewState>,
) -> (TextView, bool) {
    message_body_stateful_found(
        text,
        mentions,
        edited,
        diagrams,
        refs,
        Vec::new(),
        state_for_source,
    )
}

/// Like [`message_body_found`], backed by a caller-retained [`Entity<TextViewState>`].
pub fn message_body_stateful_found(
    text: impl Into<SharedString>,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<&DiagramContext>,
    refs: Option<&crate::views::refs::markdown::RefsBody>,
    code_marks: Vec<CodeMark>,
    state_for_source: impl FnOnce(&SharedString) -> Entity<TextViewState>,
) -> (TextView, bool) {
    build_message_body(
        text.into(),
        mentions,
        edited,
        diagrams.map(diagrams_of),
        refs,
        code_folds_of(diagrams),
        code_marks,
        |source| {
            let state = state_for_source(source);
            TextView::new(&state).selectable(true)
        },
    )
}

/// What a body does with its long code fences.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeFolds {
    /// Nothing: they are drawn whole, with no 展开 or 收起.
    None,
    /// Each shows its first lines until the person opens it.
    Folded,
    /// Each is open until the person closes it (something points into this body).
    Open,
}

/// The diagrams of a body: where the body lives, and whether it still streams.
struct DiagramsOf {
    home: DiagramHome,
    streaming: bool,
}

fn diagrams_of(d: &DiagramContext) -> DiagramsOf {
    DiagramsOf {
        home: DiagramHome::Message {
            message_id: d.message_id.clone(),
            topic_id: d.topic_id.clone(),
        },
        streaming: d.streaming,
    }
}

fn code_folds_of(diagrams: Option<&DiagramContext>) -> CodeFolds {
    // A long code fence of a finished timeline message is folded; while
    // the body streams its text still changes under the fold.
    match diagrams {
        Some(d) if !d.streaming && d.open_code => CodeFolds::Open,
        Some(d) if !d.streaming => CodeFolds::Folded,
        _ => CodeFolds::None,
    }
}

fn extensions_parser_revision(
    has_mentions: bool,
    inline: bool,
    diagram_plugin: Option<&DiagramPlugin>,
    table_plugin: Option<&crate::views::refs::markdown::TablePlugin>,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    has_mentions.hash(&mut h);
    inline.hash(&mut h);
    if let Some(d) = diagram_plugin {
        1u8.hash(&mut h);
        d.allowed.hash(&mut h);
        d.home.hash(&mut h);
        d.block_offset.hash(&mut h);
    }
    if let Some(tp) = table_plugin {
        2u8.hash(&mut h);
        tp.body.message_id.hash(&mut h);
        tp.body.block_offset.hash(&mut h);
        tp.body.author.hash(&mut h);
        tp.body.group_id.hash(&mut h);
        tp.body.topic_id.hash(&mut h);
        for (ix, (k, r)) in tp.blocks.iter().enumerate() {
            if *k == MdBlock::Table {
                ix.hash(&mut h);
                r.start.hash(&mut h);
                r.end.hash(&mut h);
            }
        }
    }
    h.finish().max(1)
}

#[allow(clippy::too_many_arguments)]
fn build_message_body(
    text: SharedString,
    mentions: &[MentionTarget],
    edited: bool,
    diagrams: Option<DiagramsOf>,
    refs: Option<&crate::views::refs::markdown::RefsBody>,
    code_folds: CodeFolds,
    code_marks: Vec<CodeMark>,
    make_view: impl FnOnce(&SharedString) -> TextView,
) -> (TextView, bool) {
    let streaming = diagrams.as_ref().is_some_and(|d| d.streaming);
    let prepared = prepare_body(text, mentions, edited, streaming);
    let inline = prepared.inline;
    // The whole body, and the one drawn (its long code fences cut).
    let full_source = prepared.source.clone();
    let fold_code = code_folds != CodeFolds::None;
    let (source, folded) = if fold_code && prepared.has_code_hint {
        let cut = fold::fold_code_remembered(&full_source, code_folds == CodeFolds::Open);
        if cut == full_source.as_str() {
            (full_source.clone(), false)
        } else {
            (SharedString::from(cut), true)
        }
    } else {
        (full_source.clone(), false)
    };
    let folded_blocks = std::cell::OnceCell::<MdBlockRanges>::new();
    let blocks_for_drawn = || -> &MdBlockRanges {
        if folded {
            folded_blocks.get_or_init(|| std::sync::Arc::from(top_level_blocks(&source)))
        } else {
            prepared.blocks()
        }
    };
    let block_offset = refs.map_or(0, |r| r.block_offset);
    let diagram_plugin = diagrams.and_then(|d| {
        let allowed = if folded {
            std::sync::Arc::from(crate::diagrams::diagram_fences(&source, d.streaming))
        } else {
            prepared.diagram_fences.clone()
        };
        (!allowed.is_empty()).then(|| DiagramPlugin {
            allowed,
            home: d.home,
            // inc-refs: `md:<index>` of each fence (REFS §A2.1), counted in the stored body.
            blocks: blocks_for_drawn().clone(),
            block_offset,
        })
    });
    // --- inc-refs: tables and code fences can be referenced ---
    let refs = refs.filter(|r| !r.message_id.is_empty());
    let table_plugin = refs.filter(|_| prepared.has_pipes).and_then(|r| {
        let blocks = blocks_for_drawn();
        blocks.iter().any(|(k, _)| *k == MdBlock::Table).then(|| {
            crate::views::refs::markdown::TablePlugin::with_blocks(r.clone(), blocks.clone())
        })
    });
    let code_refs = refs
        .filter(|_| {
            prepared.has_code_hint && prepared.blocks().iter().any(|(k, _)| *k == MdBlock::Code)
        })
        .map(|r| (r.clone(), full_source));
    // --- end inc-refs ---
    let mut extensions = base_extensions(prepared.has_mentions, inline);
    if diagram_plugin.is_some() || table_plugin.is_some() {
        let rev = extensions_parser_revision(
            prepared.has_mentions,
            inline,
            diagram_plugin.as_ref(),
            table_plugin.as_ref(),
        );
        if let Some(d) = diagram_plugin {
            extensions = extensions.plugin(d);
        }
        if let Some(tp) = table_plugin {
            extensions = extensions.plugin(tp);
        }
        extensions = extensions.parser_revision(rev);
    }
    let view = make_view(&source)
        .text_size(crate::theme::type_scale::MESSAGE.0)
        .line_height(crate::theme::type_scale::MESSAGE.1)
        .style(shared_body_style())
        .markdown_extensions(extensions)
        .code_block_highlighter(code::marked_highlighter(code_marks))
        .code_block_backdrop(|code, _window, cx| {
            diff_lines(&code.code(), code.lang().as_deref(), cx)
        })
        .code_block_actions(move |code, _window, cx| {
            // The highlighter is built without the app: it learns the colors here.
            code::sync_colors(cx);
            let shown = code.code();
            // A long fence: the actions work on its whole code, not the lines drawn.
            let fold = fold_code.then(|| fold::fold_of(&shown)).flatten();
            let text: SharedString = match &fold {
                Some(f) => f.full.clone().into(),
                None => shown.clone(),
            };
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut hasher);
            let hash = hasher.finish();
            let k = theme::colors(cx);
            let language = code.lang().and_then(|info| code::label(&info)).map(|name| {
                div()
                    .px(theme::space::S4)
                    .text_size(theme::type_scale::META.0)
                    .line_height(theme::type_scale::META.1)
                    .font_family(crate::theme::ui_font_family())
                    .text_color(k.text_3)
                    .child(name)
            });
            let toggle =
                |part: &str, open: bool, label: String, style: crate::ui::native::PushStyle| {
                    let full = text.clone();
                    crate::ui::native::push_button(
                        ElementId::Name(format!("fold-code-{part}-{hash:x}").into()),
                        label,
                        style,
                        crate::ui::native::PushSize::Small,
                        cx,
                    )
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        fold::set_code_open(&full, open);
                        cx.refresh_windows();
                    })
                };
            let lines = fold.as_ref().map_or(0, |f| f.lines).to_string();
            // 收起 sits in the strip; 展开 sits on the cut line, where the code stops.
            let collapse = fold.as_ref().filter(|f| f.open).map(|_| {
                toggle(
                    "top",
                    false,
                    t::CODE_COLLAPSE.to_string(),
                    crate::ui::native::PushStyle::Ghost,
                )
            });
            // The line under the code's last one, or the cut line of a folded block: an
            // outline button, as text on the code's fill reads as code, with its edge on the
            // copy glyph's.
            let at_end = |line: usize, button: gpui_component::button::Button| {
                use crate::ui::native::tokens::text;
                div()
                    .absolute()
                    .top(CODE_STRIP - px(8.) + text::MONO.1 * line as f32 - theme::space::S4)
                    .right(CODE_END_INSET)
                    .child(button)
            };
            let expand = fold.as_ref().filter(|f| !f.open).map(|_| {
                at_end(
                    crate::ui::native::metrics::CODE_FOLD_LINES,
                    toggle(
                        "end",
                        true,
                        crate::copy::fill(t::CODE_EXPAND, &[("n", &lines)]),
                        crate::ui::native::PushStyle::Outline,
                    ),
                )
            });
            // A long open block folds again where the reading stopped, too: the strip's
            // 收起 has scrolled away by then.
            let collapse_end = fold.as_ref().filter(|f| f.open).map(|f| {
                at_end(
                    f.lines,
                    toggle(
                        "end",
                        false,
                        t::CODE_COLLAPSE.to_string(),
                        crate::ui::native::PushStyle::Outline,
                    ),
                )
            });
            let copy = Clipboard::new(ElementId::Name(format!("copy-code-{hash:x}").into()))
                .value(text.clone())
                .tooltip(t::COPY_CODE);
            // inc-refs: 问这里 on a code fence references the whole fence.
            let ask = code_refs
                .as_ref()
                .filter(|_| crate::views::refs::enabled(cx))
                .and_then(|(body, source)| {
                    crate::views::refs::markdown::code_target(body, source, &text)
                })
                .map(|target| {
                    let hover = format!("code-{}-{hash:x}", target.block_id);
                    let button = crate::views::refs::affordance::hover_button(
                        &hover,
                        std::rc::Rc::new(move |_: &gpui::App| target.clone()),
                        cx,
                    );
                    (hover, button)
                });
            let (ask_hover, ask): (Option<String>, Option<gpui::AnyElement>) = ask.unzip();
            div()
                .id(ElementId::Name(format!("code-actions-{hash:x}").into()))
                .h(CODE_ACTIONS)
                .flex()
                .items_center()
                .gap(theme::space::S4)
                // Resting anywhere on the strip offers 问这里.
                .when_some(ask_hover, |d, hover| {
                    d.on_hover(crate::views::refs::affordance::track_hover(hover))
                })
                .children(code_end_cover(&shown, cx))
                // The hidden 问这里 keeps its width: it goes first, so the language
                // rests beside the copy button.
                .children(ask)
                .children(language)
                .children(collapse)
                .child(copy)
                .child(code_edge_fade(&shown, cx))
                .children(expand)
                .children(collapse_end)
        })
        .on_link_click(|url, _event, _window, cx| {
            if let Some(url) = safe_link(url) {
                cx.open_url(url);
            }
        });
    (view, inline)
}

/// Tables and code blocks in a body (§15): table columns take their content
/// width and the table scrolls sideways once it is wider than the message;
/// code never wraps and scrolls sideways; the code block's copy button sits in
/// its own top strip, clear of the first line.
fn body_style() -> TextViewStyle {
    let mut table = StyleRefinement::default();
    table.overflow.x = Some(Overflow::Scroll);
    TextViewStyle::default()
        .table(table)
        .code_block(code_block_style())
        .code_block_one_line(
            StyleRefinement::default()
                .pt(CODE_ONE_LINE_PAD)
                .pb(CODE_ONE_LINE_PAD)
                .pr(crate::ui::native::metrics::CODE_BLOCK_ONE_LINE_END),
            Some(CODE_ONE_LINE_ACTIONS_TOP),
        )
}

use crate::ui::native::metrics::{
    CODE_BLOCK_ACTIONS as CODE_ACTIONS, CODE_BLOCK_ACTIONS_INSET as CODE_ACTIONS_INSET,
    CODE_BLOCK_END_INSET as CODE_END_INSET,
    CODE_BLOCK_ONE_LINE_ACTIONS_TOP as CODE_ONE_LINE_ACTIONS_TOP,
    CODE_BLOCK_ONE_LINE_PAD as CODE_ONE_LINE_PAD, CODE_BLOCK_PAD_BOTTOM as CODE_PAD_BOTTOM,
    CODE_BLOCK_STRIP as CODE_STRIP,
};

/// The code block (§2.4, §2.17; review 2 R1-04):
/// - one width: the in-thread width (640), or the column when it is
///   narrower. A definite 640 capped at 100 % makes a short block as wide as
///   a long one, also when its message has nothing else to set the width;
/// - a long line never wraps: the block scrolls sideways (trackpad, or ⇧ and
///   the wheel) and the line ends 16 before the right edge when scrolled to
///   its end;
/// - the actions (问这里, copy) sit in a 28 strip at the top and stay pinned
///   while the code scrolls: `overflow.y = Scroll` makes the block a scroll
///   viewport with its actions outside the scrolled content (the block has
///   no max height, so it never scrolls vertically and a vertical wheel
///   passes to the thread);
/// - mono 13/20, so the edge fade ([`code_edge_fade`]) knows its height.
fn code_block_style() -> StyleRefinement {
    use crate::ui::native::tokens::{layout, text};
    let mut code = StyleRefinement::default()
        .pt(CODE_STRIP)
        .pb(CODE_PAD_BOTTOM)
        .pr(theme::space::S16)
        .w(layout::IN_THREAD)
        .max_w_full()
        .text_size(text::MONO.0)
        .line_height(text::MONO.1)
        .flex()
        .flex_row()
        .items_start();
    code.overflow.x = Some(Overflow::Scroll);
    code.overflow.y = Some(Overflow::Scroll);
    code.text.white_space = Some(WhiteSpace::Nowrap);
    code
}

/// A block of one line has no action strip: its actions sit on the line.
pub(crate) fn code_is_one_line(code: &str) -> bool {
    !code.trim_end_matches('\n').contains('\n')
}

/// The `+` and `-` lines of a diff fence: each tint runs the block's whole inner width,
/// as a Card v2 diff row does (a text run's own background would stop at its last letter).
/// It holds while the code scrolls sideways; a tint this light leaves the text over it as
/// it is.
fn diff_lines(code: &str, info: Option<&str>, cx: &App) -> gpui::Div {
    use crate::ui::native::tokens::{card_v2, layout, text};
    let k = theme::colors(cx);
    let first_line = if code_is_one_line(code) {
        CODE_ONE_LINE_PAD
    } else {
        CODE_STRIP
    };
    // The block's own width: 640, or the column when that is narrower.
    div().relative().w(layout::IN_THREAD).max_w_full().children(
        code::diff_lines(code, info.unwrap_or_default())
            .into_iter()
            .map(|(line, added)| {
                div()
                    .absolute()
                    .top(layout::BORDER + first_line + text::MONO.1 * line as f32)
                    .left(layout::BORDER)
                    .right(layout::BORDER)
                    .h(text::MONO.1)
                    .bg(if added { k.ok } else { k.bad }.opacity(card_v2::DIFF_FILL))
            }),
    )
}

/// The scroll cue of a code block (§2.17 "never a hard clip"): a 16 fade
/// from transparent to the block fill over the block's right padding, from
/// under the action strip to the bottom padding. A line that fits ends
/// before it (the 16 padding), so the fade shows only on a line that runs
/// past the edge, where it softens the cut into a cue that the block
/// scrolls. It is drawn from the pinned actions, so it stays at the edge
/// while the code scrolls. On a block of one line the actions share the line, so the
/// fade ends at their leading edge.
fn code_edge_fade(code: &str, cx: &App) -> impl IntoElement {
    use crate::ui::native::tokens::{layout, text};
    let lines = code.trim_end_matches('\n').lines().count().max(1) as f32;
    let fill = gpui_component::ActiveTheme::theme(cx).muted;
    // The actions sit 8 in from the block's top and right edges (gpui-base);
    // the fade starts at the end of the strip and stops at the last line.
    let inset = CODE_ACTIONS_INSET;
    div()
        .absolute()
        .map(|d| {
            if code_is_one_line(code) {
                d.top(layout::BORDER + CODE_ONE_LINE_PAD - CODE_ONE_LINE_ACTIONS_TOP)
                    .right(gpui::relative(1.))
            } else {
                // Inside the block's 1 px border.
                d.top(CODE_STRIP - inset).right(px(1.) - inset)
            }
        })
        .w(theme::space::S16)
        .h(text::MONO.1 * lines)
        .bg(gpui::linear_gradient(
            90.,
            gpui::linear_color_stop(fill.opacity(0.), 0.),
            gpui::linear_color_stop(fill, 1.),
        ))
}

/// A block of one line scrolls under its actions: this fills the inset between them and the
/// block's edge, so no cut letter shows past the copy button. It starts under the button, to
/// close the actions' rounded corners too.
fn code_end_cover(code: &str, cx: &App) -> Option<gpui::Div> {
    use crate::ui::native::tokens::{layout, text};
    code_is_one_line(code).then(|| {
        div()
            .absolute()
            .top(layout::BORDER + CODE_ONE_LINE_PAD - CODE_ONE_LINE_ACTIONS_TOP)
            // Inside the block's 1 px border.
            .right(layout::BORDER - CODE_ACTIONS_INSET)
            .w(CODE_ACTIONS_INSET * 2. - layout::BORDER)
            .h(text::MONO.1)
            .bg(gpui_component::ActiveTheme::theme(cx).muted)
    })
}

// --- v11/inc-diagrams: ```mermaid fences drawn as diagrams (REFS §B1) ---
/// The message a body belongs to, for diagrams: refs need its id, and a streaming body
/// shows its fences as code until the final text arrives.
#[derive(Clone, Debug)]
pub struct DiagramContext {
    pub message_id: String,
    pub topic_id: String,
    pub streaming: bool,
    /// A search, ⌘F or a reference jump pointed into this body: its long code
    /// fences stay open, since what is pointed at may be past their cut.
    pub open_code: bool,
}

/// Draws the first [`crate::diagrams::MAX_PER_MESSAGE`] closed ```mermaid fences of a
/// finished body as diagrams; every other fence stays a code block.
struct DiagramPlugin {
    /// Byte offsets of the opening lines of the fences to draw.
    allowed: std::sync::Arc<[usize]>,
    home: DiagramHome,
    blocks: MdBlockRanges,
    block_offset: usize,
}

struct DiagramNode {
    source: String,
    offset: usize,
    index: Option<usize>,
    /// Diagrams drawn in this body (the `{block}` segment is omitted when there is one).
    count: usize,
    home: DiagramHome,
}

/// Where the body of a diagram fence lives.
#[derive(Clone, Debug, Hash)]
enum DiagramHome {
    Message {
        message_id: String,
        topic_id: String,
    },
    Document(DocContext),
}

impl MarkdownPlugin for DiagramPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "diagram"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        if code.meta.is_some() || !crate::diagrams::is_diagram_info(code.lang.as_deref()?) {
            return None;
        }
        let at = cx.offset() + node.position()?.start.offset;
        let offset = *self.allowed.iter().find(|a| at >= **a && at <= **a + 3)?;
        Some(
            MarkdownNode::new(
                "diagram",
                DiagramNode {
                    source: code.value.clone(),
                    offset,
                    index: self
                        .blocks
                        .iter()
                        .position(|(_, r)| r.start <= at && at < r.end.max(r.start + 1))
                        .map(|i| i + self.block_offset),
                    count: self.allowed.len(),
                    home: self.home.clone(),
                },
            )
            .text(code.value.clone()),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Some(d) = node.data::<DiagramNode>() else {
            return div().into_any_element();
        };
        let (id, message_id, topic_id, artifact, index) = match &d.home {
            DiagramHome::Message {
                message_id,
                topic_id,
            } => (
                format!("{message_id}-{}", d.offset),
                Some(message_id.clone()),
                Some(topic_id.clone()),
                None,
                d.index,
            ),
            // A node of a document's diagram is not referenced: the block index of
            // a reference is counted in a message body, and a document is drawn in
            // parts. Without an index the diagram offers no 问这里.
            DiagramHome::Document(doc) => (
                format!(
                    "{}-v{}-p{}-{}",
                    doc.artifact_id, doc.version, doc.part, d.offset
                ),
                None,
                None,
                Some((doc.artifact_id.clone(), doc.version)),
                None,
            ),
        };
        let spec = crate::diagrams::view::InlineSpec {
            id: id.into(),
            source: d.source.clone(),
            title: None,
            caption: None,
            alt: None,
            origin: crate::diagrams::DiagramSource {
                message_id,
                topic_id,
                artifact,
                block: crate::diagrams::DiagramBlock::MarkdownFence {
                    offset: d.offset,
                    index,
                },
                block_name: crate::views::refs::parts::block_name(
                    None,
                    crate::views::refs::parts::BlockKind::Diagram,
                    d.count,
                ),
            },
        };
        div()
            .w_full()
            .py(theme::space::S4)
            .child(crate::diagrams::view::inline(spec, window, cx))
            .into_any_element()
    }
}
// --- end v11/inc-diagrams ---

/// Renders the `（已编辑）` link that [`append_edited_mark`] puts after the
/// last line: `meta` 12/16 `text-3`, 4 pt after the text, on the line's
/// baseline. It is not a link.
struct EditedPlugin;

impl MarkdownPlugin for EditedPlugin {
    fn name(&self) -> &str {
        "edited"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Link(link) = node else {
            return None;
        };
        if link.url != EDITED_SCHEME {
            return None;
        }
        Some(MarkdownNode::new("edited", ()).text(t::EDITED))
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        node.data::<()>()?;
        let k = theme::colors(cx);
        let size = theme::type_scale::META.0;
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&context.text_style().font());
        let ascent = text_system.ascent(font_id, size);
        let descent = text_system.descent(font_id, size).abs();
        let mark = div()
            .ml(theme::space::S4)
            .text_size(size)
            .line_height(ascent + descent)
            .text_color(k.text_3)
            .child(node.as_text().to_string());
        Some(InlineElement::new(mark).with_baseline(ascent))
    }
}

/// A mention in a body.
struct Mention {
    id: String,
    me: bool,
    /// The full-width mark right before the mention, if any.
    after: Option<char>,
}

/// Renders mention links (`[@name](<mention:id>)`, made by
/// [`link_mentions`]) as foreground 500 text; a mention of me also sits on
/// the muted fill, radius 4, padding 0 2. Clicking one opens the member.
struct MentionPlugin;

impl MarkdownPlugin for MentionPlugin {
    fn name(&self) -> &str {
        "mention"
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Link(link) = node else {
            return None;
        };
        let (target, me) = if let Some(rest) = link.url.strip_prefix(MENTION_ME_SCHEME) {
            (rest, true)
        } else {
            (link.url.strip_prefix(MENTION_SCHEME)?, false)
        };
        let (id, after) = match target.split_once(AFTER_MARK) {
            Some((id, mark)) => (id, mark.chars().next()),
            None => (target, None),
        };
        let label: String = link
            .children
            .iter()
            .map(|child| match child {
                markdown_ast::Node::Text(text) => text.value.as_str(),
                _ => "",
            })
            .collect();
        Some(
            MarkdownNode::new(
                "mention",
                Mention {
                    id: id.to_string(),
                    me,
                    after,
                },
            )
            .text(label),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<InlineElement> {
        let mention = node.data::<Mention>()?;
        // A mention is foreground 500 (COMPLETENESS.md D3, §1.3: no state
        // color on text, review 2 R1-05); a mention of me also gets the
        // muted fill, so it still stands out without a color.
        let k = crate::ui::native::native_colors(cx);
        // The text covers the font's ascent and descent and sits on the
        // line's baseline.
        let text_system = window.text_system();
        let font_id = text_system.resolve_font(&context.text_style().font());
        let ascent = text_system.ascent(font_id, context.font_size());
        // CoreText reports the descent below the baseline as a negative number.
        let descent = text_system.descent(font_id, context.font_size()).abs();
        // A full-width mark right before the pill ends its text run, and
        // CoreText sets a run-final mark half wide: take the rest back.
        let gap = mention.after.map_or(gpui::Pixels::ZERO, |mark| {
            let style = context.text_style();
            let width = |t: String| {
                let run = style.to_run(t.len());
                text_system
                    .shape_line(t.into(), context.font_size(), &[run], None)
                    .width
            };
            let x = width("x".into());
            let inside = width(format!("{mark}x")) - x;
            let at_end = width(mark.to_string());
            (inside - at_end).max(gpui::Pixels::ZERO)
        });
        let member = mention.id.clone();
        let at = node.source_range().map_or(0, |r| r.start);
        let pill = div()
            .id(ElementId::Name(format!("mention-{member}-{at}").into()))
            .ml(gap)
            .text_color(k.label)
            .font_weight(theme::MEDIUM_WEIGHT)
            .line_height(ascent + descent)
            .when(mention.me, |el| {
                el.bg(k.fill)
                    .rounded(crate::ui::native::tokens::radius::CHECKBOX)
                    .px(theme::space::S2)
            })
            .cursor_pointer()
            .when(!mention.me, move |el| {
                el.on_click(move |_, _, cx| crate::views::nav::open_dm_with(member.clone(), cx))
            })
            .child(node.as_text().to_string());
        Some(InlineElement::new(pill).with_baseline(ascent))
    }
}

/// Whether the first strong letter of `text` is right to left (Hebrew,
/// Arabic and their presentation forms): the paragraph's direction under
/// `dir="auto"` (F15).
pub fn starts_rtl(text: &str) -> bool {
    text.chars().find(|c| c.is_alphabetic()).is_some_and(|c| {
        matches!(c as u32,
                0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_search_hit_marks_its_words_outside_code() {
        assert_eq!(
            super::mark_query("压测消息：`压测` 和压测", "压测"),
            "<b><u>压测</u></b>消息：`压测` 和<b><u>压测</u></b>"
        );
        assert_eq!(
            super::mark_query("```\n压测\n```\n", "压测"),
            "```\n压测\n```\n"
        );
        assert_eq!(
            super::mark_query("see https://x/压测", "压测"),
            "see https://x/压测"
        );
    }

    use super::safe_link;

    #[test]
    fn opens_only_web_and_mail_links() {
        assert_eq!(
            safe_link("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1")
        );
        assert_eq!(safe_link("HTTP://example.com"), Some("HTTP://example.com"));
        assert_eq!(
            safe_link("mailto:a@example.com"),
            Some("mailto:a@example.com")
        );
        assert_eq!(safe_link("javascript:alert(1)"), None);
        assert_eq!(safe_link("file:///etc/passwd"), None);
        assert_eq!(safe_link("someapp://open"), None);
        assert_eq!(safe_link("https:example.com"), None);
        assert_eq!(safe_link("https://a\nb"), None);
        assert_eq!(safe_link("example.com"), None);
        assert_eq!(safe_link("http:"), None);
    }

    #[test]
    fn prepare_body_caches_blocks_mentions_and_isolates_streaming_bursts() {
        use super::{MdBlock, MentionTarget, prepare_body};
        use std::rc::Rc;

        // Empty input and plain text reuse the exact `PreparedBody` allocation.
        let empty1 = prepare_body("".into(), &[], false, false);
        let empty2 = prepare_body("".into(), &[], false, false);
        assert!(Rc::ptr_eq(&empty1, &empty2));
        assert_eq!(empty1.source.as_ref(), "");
        assert!(!empty1.inline);

        // Changing mention targets changes `@name` linking while plain text without `@` shares.
        let m_a = [MentionTarget {
            name: "Alice".into(),
            id: "u1".into(),
            me: false,
        }];
        let m_me = [MentionTarget {
            name: "Alice".into(),
            id: "u1".into(),
            me: true,
        }];
        let plain_a = prepare_body("hello world".into(), &m_a, false, false);
        let plain_me = prepare_body("hello world".into(), &m_me, false, false);
        assert!(Rc::ptr_eq(&plain_a, &plain_me));

        let at_a = prepare_body("hi @Alice".into(), &m_a, false, false);
        let at_me = prepare_body("hi @Alice".into(), &m_me, false, false);
        assert!(!Rc::ptr_eq(&at_a, &at_me));
        assert_ne!(at_a.source, at_me.source);

        // Edited mark: inline on paragraphs, non-inline after a code fence.
        let ed_para = prepare_body("hello".into(), &[], true, false);
        assert!(ed_para.inline);
        let ed_code = prepare_body("```rs\nlet x = 1;\n```".into(), &[], true, false);
        assert!(!ed_code.inline);

        // Table + Mermaid diagram: `blocks()` is computed once and distinguishes streaming.
        let rich = "| a | b |\n| - | - |\n| 1 | 2 |\n\n```mermaid\ngraph TD; A-->B;\n```";
        let streaming = prepare_body(rich.into(), &[], false, true);
        let finished = prepare_body(rich.into(), &[], false, false);
        assert!(streaming.diagram_fences.is_empty());
        assert_eq!(finished.diagram_fences.len(), 1);
        let blocks1 = finished.blocks().clone();
        let blocks2 = finished.blocks().clone();
        assert!(std::sync::Arc::ptr_eq(&blocks1, &blocks2));
        assert!(blocks1.iter().any(|(k, _)| *k == MdBlock::Table));

        // 2,000 streaming token updates must NOT evict `finished` from the stationary cache.
        for i in 0..2_000 {
            let s = format!("streaming token {i}");
            let _ = prepare_body(s.into(), &[], false, true);
        }
        let finished_after = prepare_body(rich.into(), &[], false, false);
        assert!(Rc::ptr_eq(&finished, &finished_after));

        // Rotating past 1,200 stationary entries keeps recently-touched entries via 2-gen promotion.
        for i in 0..700 {
            let _ = prepare_body(format!("msg-{i}").into(), &[], false, false);
            if i == 550 {
                // Touch `finished` while it sits in `prev` so it promotes to `cur`.
                let promoted = prepare_body(rich.into(), &[], false, false);
                assert!(Rc::ptr_eq(&finished, &promoted));
            }
        }
        let still_hot = prepare_body(rich.into(), &[], false, false);
        assert!(Rc::ptr_eq(&finished, &still_hot));
    }

    #[gpui::test]
    fn card_markdown_cache_retains_state_across_offscreen_frames(cx: &mut gpui::TestAppContext) {
        use gpui::{ElementId, IntoElement as _, ParentElement as _, Render, div};

        cx.update(gpui_component::init);
        struct Harness {
            show: bool,
            text: &'static str,
        }
        impl Render for Harness {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                if self.show {
                    div()
                        .child(super::message_body_cached(
                            "card-md-test",
                            self.text,
                            &[],
                            cx,
                        ))
                        .into_any_element()
                } else {
                    div().into_any_element()
                }
            }
        }

        let (view, cx) = cx.add_window_view(|_, _| Harness {
            show: true,
            text: "**结论：**`let x = 1;`",
        });
        cx.run_until_parked();
        let key = ElementId::from("card-md-test");
        let id1 = cx
            .read(|app| super::cached_card_body_id(&key, app))
            .expect("cached on first paint");

        // Simulate scrolling off-screen: `Harness` renders an empty `div()`.
        view.update(cx, |h, cx| {
            h.show = false;
            cx.notify();
        });
        cx.run_until_parked();

        // Scroll back on-screen: must reuse the exact same `Entity<TextViewState>`.
        view.update(cx, |h, cx| {
            h.show = true;
            cx.notify();
        });
        cx.run_until_parked();
        let id2 = cx
            .read(|app| super::cached_card_body_id(&key, app))
            .expect("retained across offscreen frame");
        assert_eq!(id1, id2);

        // Updating text updates the existing `TextViewState` in place without reallocating entity.
        view.update(cx, |h, cx| {
            h.text = "**结论：**`let x = 2;`";
            cx.notify();
        });
        cx.run_until_parked();
        let id3 = cx
            .read(|app| super::cached_card_body_id(&key, app))
            .expect("retained on text update");
        assert_eq!(id1, id3);
    }

    #[test]
    fn indented_code_block_sets_code_hint_and_extracts_code_block() {
        let p = super::prepare_body(
            "示例：\n\n    let x = 1;\n    let y = 2;\n".into(),
            &[],
            false,
            false,
        );
        assert!(p.has_code_hint);
        assert!(p.blocks().iter().any(|(k, _)| *k == super::MdBlock::Code));
        let plain = super::prepare_body("普通消息，没有代码块".into(), &[], false, false);
        assert!(!plain.has_code_hint);
    }

    #[test]
    fn table_plugin_parser_revision_changes_when_table_offsets_shift() {
        use crate::views::refs::markdown::{RefsBody, TablePlugin};

        let body = RefsBody {
            group_id: "g1".into(),
            topic_id: "t1".into(),
            message_id: "m1".into(),
            author: "小码".into(),
            block_offset: 0,
        };
        let table = "| A | B |\n| - | - |\n| 1 | 2 |\n";
        let short_prefix = format!("简短前缀\n\n{table}");
        let long_prefix = format!("展开后的长代码块或 ⌘F 高亮前缀，让表格字节偏移后移\n\n{table}");
        let tp_short = TablePlugin::new(body.clone(), &short_prefix);
        let tp_same = TablePlugin::new(body.clone(), &short_prefix);
        let tp_shifted = TablePlugin::new(body.clone(), &long_prefix);

        let rev_short = super::extensions_parser_revision(false, false, None, Some(&tp_short));
        let rev_same = super::extensions_parser_revision(false, false, None, Some(&tp_same));
        let rev_shifted = super::extensions_parser_revision(false, false, None, Some(&tp_shifted));
        assert_eq!(rev_short, rev_same);
        assert_ne!(
            rev_short, rev_shifted,
            "shifting byte offsets above a Markdown table must bump parser_revision"
        );

        let mut renamed = body;
        renamed.author = "新名字".into();
        let tp_renamed = TablePlugin::new(renamed, &short_prefix);
        let rev_renamed = super::extensions_parser_revision(false, false, None, Some(&tp_renamed));
        assert_ne!(rev_short, rev_renamed);
    }
}

#[cfg(test)]
mod text_tests;

#[cfg(test)]
mod rtl_tests {
    #[test]
    fn the_first_strong_letter_sets_the_direction() {
        assert!(super::starts_rtl("مرحبا بالعالم 123"));
        assert!(super::starts_rtl("12 שלום"));
        assert!(!super::starts_rtl("你好 مرحبا"));
        assert!(!super::starts_rtl("hello"));
    }
}
