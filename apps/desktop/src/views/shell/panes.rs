//! The right pane of the shell: one entity per pane kind, the width each
//! one takes, and the container that shows a pane (no entrance motion) and
//! floats it over the page in a narrow window.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, Styled, Subscription, Window, div,
};

use crate::{
    app::{Changes, RightPane, Services},
    ui::native::metrics,
    views::{
        artifact_page::pane::ArtifactPane,
        group_page::info::GroupInfoPane,
        live::LivePane,
        side_chat::SideChat,
        topic_rail::{ChangesPane, TopicRail},
    },
};

/// Re-renders a page or pane entity when the provider or navigation
/// changes. Feature tracks narrow this to what they read.
pub fn watch<T: 'static>(services: &Services, cx: &mut Context<T>) -> Vec<Subscription> {
    use crate::data::Change;
    vec![
        cx.subscribe(&services.hub, |_, _, changes: &Changes, cx| {
            if changes.any(|c| !matches!(c, Change::Typing { .. } | Change::Draft { .. })) {
                cx.notify();
            }
        }),
        cx.observe(&services.nav, |_, _, cx| cx.notify()),
    ]
}

/// The pane entities of one main window, constructed lazily on first open.
pub struct Panes {
    services: Services,
    nav: Entity<crate::app::Navigation>,
    topic_rail: Option<Entity<TopicRail>>,
    changes: Option<Entity<ChangesPane>>,
    side_chat: Option<Entity<SideChat>>,
    live: Option<Entity<LivePane>>,
    artifact: Option<Entity<ArtifactPane>>,
    group_info: Option<Entity<GroupInfoPane>>,
}

impl Panes {
    pub fn new(services: &Services) -> Self {
        Self {
            services: services.clone(),
            nav: services.nav.clone(),
            topic_rail: None,
            changes: None,
            side_chat: None,
            live: None,
            artifact: None,
            group_info: None,
        }
    }

    /// The default width `pane` takes; zero for none. One width for every
    /// kind (D13); the shell draws the width the person dragged it to
    /// (`Column::RightPane`). The panes' own `PaneView::width` is not asked,
    /// so the trailing column never jumps between screens.
    pub fn width(&self, pane: &RightPane, _window_w: Pixels, _cx: &App) -> Pixels {
        pane_width(pane)
    }

    fn view(
        &mut self,
        pane: &RightPane,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui::AnyView> {
        let s = &self.services;
        Some(match pane {
            RightPane::None => return None,
            RightPane::TopicRail => self
                .topic_rail
                .get_or_insert_with(|| cx.new(|cx| TopicRail::new(s.clone(), cx)))
                .clone()
                .into(),
            RightPane::Changes => self
                .changes
                .get_or_insert_with(|| cx.new(|cx| ChangesPane::new(s.clone(), cx)))
                .clone()
                .into(),
            RightPane::SideChat(_) => self
                .side_chat
                .get_or_insert_with(|| cx.new(|cx| SideChat::new(s.clone(), window, cx)))
                .clone()
                .into(),
            RightPane::Live(_) => self
                .live
                .get_or_insert_with(|| cx.new(|cx| LivePane::new(s.clone(), cx)))
                .clone()
                .into(),
            RightPane::Artifact { .. } => self
                .artifact
                .get_or_insert_with(|| cx.new(|cx| ArtifactPane::new(s.clone(), cx)))
                .clone()
                .into(),
            RightPane::GroupInfo => self
                .group_info
                .get_or_insert_with(|| cx.new(|cx| GroupInfoPane::new(s.clone(), cx)))
                .clone()
                .into(),
        })
    }

    /// The width `pane` gets beside the page: always its one width; a
    /// window without room floats the pane over the page instead.
    pub fn fitted_width(
        &self,
        pane: &RightPane,
        window_w: Pixels,
        _room: Pixels,
        cx: &App,
    ) -> Pixels {
        self.width(pane, window_w, cx)
    }

    /// The pane in its column, `width` wide (NATIVE.md §2 inspector): edge
    /// to edge with the `sidebar` fill and a 1 px `separator` on its leading
    /// edge, the entrance, and a float over the page when the window has no
    /// room for it.
    pub fn render(
        &mut self,
        pane: &RightPane,
        width: Pixels,
        floats: bool,
        active: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let view = self.view(pane, window, cx)?;
        let kind = match pane {
            RightPane::None => "none",
            RightPane::TopicRail => "rail",
            RightPane::Changes => "changes",
            RightPane::SideChat(_) => "side-chat",
            RightPane::Live(_) => "live",
            RightPane::Artifact { .. } => "artifact",
            RightPane::GroupInfo => "group-info",
        };
        // Content starts below the toolbar row (coordinator decision). A
        // pane with its own header (单独问, 实时查看, the 产出 pane) draws it
        // in a 52 pt row at its top; the inspector panes have none, so the
        // shell starts them below the row.
        // §2.2, §2.5: every right pane starts with the h52 header band and
        // its border-b. The inspector panes get theirs here (pane name 16
        // medium, close at the far right); the others draw their own 52
        // row, and the shell lays the border line at y 52 over it.
        let k = super::chrome::colors(cx);
        let body = if let Some(title) = header_less(pane).then(|| pane_title(pane)) {
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(pane_header(title, self.nav.clone(), active, cx))
                .child(div().flex_1().min_h(gpui::px(0.)).child(view))
        } else {
            div().size_full().child(view)
        };
        // review-animations 2: a pane toggled from the keyboard (⌘⌥I, ⌘;)
        // or the toolbar appears at once; a slide that replays on every
        // toggle reads as lag.
        let _ = kind;
        let column = super::chrome::inspector_frame(width, cx).child(body).child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(metrics::TOOLBAR_ROW - gpui::px(1.))
                .h(gpui::px(1.))
                .bg(k.separator),
        );
        Some(if floats {
            // A floating pane lies over the page's toolbar row, which starts
            // a window drag on mouse down; without occluding it, that drag
            // took the press and the pane's close button never got a click.
            column
                .occlude()
                .absolute()
                .top_0()
                .right_0()
                .shadow(super::chrome::colors(cx).float())
                .into_any_element()
        } else {
            column.into_any_element()
        })
    }
}

/// The default width of a pane (D13, owner decision 2026-11-10): one
/// width, 400, for every kind, so the trailing column never jumps when one
/// pane replaces another.
pub fn pane_width(pane: &RightPane) -> Pixels {
    match pane {
        RightPane::None => gpui::px(0.),
        _ => crate::theme::RIGHT_PANE,
    }
}

/// Whether `pane` has no header row of its own (the inspector panes).
/// The name of a pane the shell draws the header for.
fn pane_title(pane: &RightPane) -> &'static str {
    match pane {
        RightPane::Changes => crate::copy::topic_rail::TITLE_CHANGES,
        RightPane::GroupInfo => crate::copy::group_page::GROUP_PAGE_INFO,
        _ => crate::copy::common::PANE_TOPIC,
    }
}

/// The header band of a right pane (§2.2): h52, px 16, the pane name 16
/// medium, a 32 ghost close button at the far right.
fn pane_header(
    title: &'static str,
    nav: Entity<crate::app::Navigation>,
    active: bool,
    cx: &App,
) -> AnyElement {
    use crate::ui::native::{IconSize, NativeType as _, icon_button_sym};
    let k = super::chrome::colors(cx);
    div()
        .flex_none()
        .h(metrics::TOOLBAR_ROW)
        .pl(metrics::INSPECTOR_PAD)
        .pr(metrics::TOOLBAR_TRAILING)
        .flex()
        .items_center()
        .gap(crate::ui::native::tokens::space::S8)
        .child(
            div()
                .flex_1()
                .min_w(gpui::px(0.))
                .n_title3()
                // As the toolbar title: secondary in a window that is not key.
                .text_color(if active { k.label } else { k.secondary })
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(title),
        )
        .child(
            icon_button_sym(
                "pane-close",
                crate::ui::Sym::Close,
                crate::copy::common::CLOSE,
                IconSize::Regular,
                cx,
            )
            .on_click(move |_, _, cx| {
                nav.update(cx, |nav, cx| nav.set_right_pane(RightPane::None, cx))
            }),
        )
        .into_any_element()
}

fn header_less(pane: &RightPane) -> bool {
    matches!(
        pane,
        RightPane::TopicRail | RightPane::Changes | RightPane::GroupInfo
    )
}
