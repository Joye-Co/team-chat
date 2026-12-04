//! The page entities of one main window and the page column (title bar +
//! body) the shell draws for the current [`Page`].

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Entity, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, Styled, Window, div, prelude::FluentBuilder as _, px,
};

use super::{PageView, TitleBarSpec, title_bar};
use crate::{
    app::{Page, RightPane, Services},
    views::{
        artifact_page::ArtifactPage, composer::ComposerView, desk::DeskPage, group_page::GroupPage,
        members_page::MembersPage, timeline::TimelineView, topic_page::TopicPage,
    },
};

pub struct Pages {
    services: Services,
    timeline: Entity<TimelineView>,
    composer: Entity<ComposerView>,
    desk: Option<Entity<DeskPage>>,
    topic: Option<Entity<TopicPage>>,
    group: Option<Entity<GroupPage>>,
    members: Option<Entity<MembersPage>>,
    artifact: Option<Entity<ArtifactPage>>,
}

impl Pages {
    pub fn new(
        services: &Services,
        timeline: Entity<TimelineView>,
        composer: Entity<ComposerView>,
    ) -> Self {
        Self {
            services: services.clone(),
            timeline,
            composer,
            desk: None,
            topic: None,
            group: None,
            members: None,
            artifact: None,
        }
    }

    fn ensure(&mut self, page: Page, cx: &mut App) {
        let s = &self.services;
        match page {
            Page::Desk => {
                self.desk
                    .get_or_insert_with(|| cx.new(|cx| DeskPage::new(s.clone(), cx)));
            }
            Page::Topic => {
                let (tl, comp) = (self.timeline.clone(), self.composer.clone());
                self.topic
                    .get_or_insert_with(|| cx.new(|cx| TopicPage::new(s.clone(), tl, comp, cx)));
            }
            Page::Group => {
                let comp = self.composer.clone();
                self.group
                    .get_or_insert_with(|| cx.new(|cx| GroupPage::new(s.clone(), comp, cx)));
            }
            Page::Members => {
                self.members
                    .get_or_insert_with(|| cx.new(|cx| MembersPage::new(s.clone(), cx)));
            }
            Page::Artifacts | Page::Artifact => {
                self.artifact
                    .get_or_insert_with(|| cx.new(|cx| ArtifactPage::new(s.clone(), cx)));
            }
        }
    }

    /// The lazily created 产出 list page, if visited.
    pub fn artifact(&self) -> Option<&Entity<ArtifactPage>> {
        self.artifact.as_ref()
    }

    /// The title bar spec and the body of `page` (lazily constructed on first visit).
    pub fn parts(&mut self, page: Page, cx: &mut App) -> (TitleBarSpec, AnyView) {
        self.ensure(page, cx);
        fn of<T: PageView>(e: &Entity<T>, cx: &App) -> (TitleBarSpec, AnyView) {
            (e.read(cx).title_bar(cx), e.clone().into())
        }
        match page {
            Page::Desk => of(self.desk.as_ref().unwrap(), cx),
            Page::Topic => of(self.topic.as_ref().unwrap(), cx),
            Page::Group => of(self.group.as_ref().unwrap(), cx),
            Page::Members => of(self.members.as_ref().unwrap(), cx),
            Page::Artifacts | Page::Artifact => of(self.artifact.as_ref().unwrap(), cx),
        }
    }

    /// The page column (NATIVE.md §2): the 52 pt toolbar row over the
    /// body, on `content`. Content that scrolls up fades out under the
    /// toolbar (the scroll edge); there is no hairline. `leading` is where
    /// the title starts; `active` is false in an inactive window.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        page: Page,
        open: &RightPane,
        leading: Pixels,
        active: bool,
        services: &Services,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let k = super::chrome::colors(cx);
        let (spec, body) = self.parts(page, cx);
        // pages track: a page with its own title bars gets none from here.
        let own_header = match page {
            Page::Group => self.group.as_ref().unwrap().read(cx).draws_own_header(cx),
            Page::Members => self.members.as_ref().unwrap().read(cx).draws_own_header(cx),
            Page::Artifacts | Page::Artifact => self
                .artifact
                .as_ref()
                .unwrap()
                .read(cx)
                .draws_own_header(cx),
            Page::Desk | Page::Topic => false,
        };
        let toolbar = !own_header && spec != TitleBarSpec::default();
        // §2.2: the header band h52 with its border-b in the flow; the body
        // scrolls under it with no fade.
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .bg(k.content)
            .when(toolbar, |el| {
                el.child(title_bar::render(
                    &spec, open, leading, active, services, window, cx,
                ))
            })
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .relative()
                    .child(div().size_full().child(body)),
            )
            .into_any_element()
    }
}

// --- v12/fx-shell: the empty state ---
/// The window of a member with no 群 yet (coordinator decision, §9.4): the
/// toolbar title 首页, then centered `secondary` Body text and two push
/// buttons, `新建群…` (Default) and `发起私聊…`. No illustration.
pub fn empty_page(leading: Pixels, active: bool, _window: &mut Window, cx: &App) -> AnyElement {
    use crate::{
        copy::{nav, rail},
        ui::native::{PushSize, PushStyle, ToolbarRow, push_button},
        views::nav::{NewGroup, StartDm},
    };
    let k = super::chrome::colors(cx);
    div()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .flex_col()
        .bg(k.content)
        .child(
            ToolbarRow::new(rail::RAIL_DESK)
                .leading_inset(leading)
                .inactive(!active),
        )
        // §2.13: the full Empty state (40 icon box, title 18, description,
        // primary sm and outline sm), centered in the page.
        .child(
            div().id("empty-state").flex_1().min_h(px(0.)).flex().child(
                crate::ui::native::Empty::new(crate::ui::Sym::Members, rail::EMPTY_NO_GROUPS_TITLE)
                    .description(nav::NO_GROUPS_HINT)
                    .action(
                        push_button(
                            "empty-new-group",
                            nav::MENU_NEW_GROUP,
                            PushStyle::Default,
                            PushSize::Small,
                            cx,
                        )
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(NewGroup), cx)),
                    )
                    .action(
                        push_button(
                            "empty-start-dm",
                            nav::MENU_START_DM,
                            PushStyle::Outline,
                            PushSize::Small,
                            cx,
                        )
                        .on_click(|_, window, cx| window.dispatch_action(Box::new(StartDm), cx)),
                    )
                    .wide(),
            ),
        )
        .into_any_element()
}
// --- end v12/fx-shell ---

/// The window while the first sync runs and no 群 has arrived yet (§2.14,
/// R2-02): the toolbar title 首页 and the 首页 skeleton in its final shapes
/// (4 KPI cards, then framed list rows). No create buttons: the member may
/// already have 群 that are still on their way.
pub fn first_sync_page(leading: Pixels, active: bool, cx: &App) -> AnyElement {
    use crate::{
        copy::rail,
        ui::native::{
            ToolbarRow,
            page::{self, SkeletonKind, m},
        },
    };
    let k = super::chrome::colors(cx);
    div()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .flex_col()
        .bg(k.content)
        .child(
            ToolbarRow::new(rail::RAIL_DESK)
                .leading_inset(leading)
                .inactive(!active),
        )
        .child(
            div()
                .id("first-sync")
                .flex_1()
                .min_h(px(0.))
                .px(m::EDGE)
                .pt(m::GUTTER)
                .flex()
                .flex_col()
                .gap(m::GUTTER)
                .child(page::skeleton_cards(4, cx))
                .child(page::skeleton_rows(
                    "first-sync-rows",
                    SkeletonKind::Row,
                    4,
                    cx,
                )),
        )
        .into_any_element()
}
