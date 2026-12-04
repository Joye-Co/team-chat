//! Extension point: the context menu of a message row, and in-place edit.
//!
//! Items: 开个话题 (a message of the 群聊: starts the 话题 and opens it; the
//! hover toolbar's 更多 leaves it out, the toolbar has its own button), 回复
//! (in the 群聊, where the toolbar's slot is 开个话题), 复制 (the Markdown
//! source), 复制链接 (a link with the product URL scheme), 编辑 (my sent
//! messages), 撤回 (my own, within 24 hours of sending; asks first; nobody
//! takes back someone else's message; the tombstone then offers 重新编辑),
//! and 重试 for a failed send. Reactions live on the hover toolbar only.
//! To add an item, add it in [`build`]; anything that changes data calls the
//! provider.

use gpui::{
    App, AppContext as _, ClipboardItem, Context, WeakEntity, Window, prelude::FluentBuilder as _,
};
use gpui_component::{
    WindowExt as _,
    button::ButtonVariant,
    input::{InputEvent, TextareaState},
    menu::{PopupMenu, PopupMenuItem},
};

use super::{Editing, TimelineView, model};
use crate::{
    copy::{common, timeline as t},
    data::{Message, SendState},
};

/// The link of a message: `<scheme>://group/<g>/topic/<t>/message/<m>`.
pub fn message_link(message: &Message) -> String {
    format!(
        "{}://group/{}/topic/{}/message/{}",
        env!("PRODUCT_URL_SCHEME"),
        message.group_id,
        message.topic_id,
        message.id
    )
}

pub(super) fn build_for_key(
    menu: PopupMenu,
    view: WeakEntity<TimelineView>,
    key: &str,
    from_toolbar: bool,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(entity) = view.upgrade() else {
        return menu;
    };
    let Some((msg, can_edit, can_recall)) = entity.read(cx).message_by_key(key).map(|m| {
        let this = entity.read(cx);
        (m.clone(), this.can_edit(m), this.can_recall(m))
    }) else {
        return menu;
    };
    build(menu, view, &msg, can_edit, can_recall, from_toolbar, cx)
}

pub(super) fn build(
    menu: PopupMenu,
    view: WeakEntity<TimelineView>,
    message: &Message,
    can_edit: bool,
    can_recall: bool,
    // The hover toolbar's 更多: 开个话题 is the toolbar's own button there.
    from_toolbar: bool,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let sent = !message.id.is_empty() && message.deleted_at.is_none();
    let failed = message.send_state == SendState::Failed;
    let m = message.clone();
    // 1.1.1: a 话题 opens from a 群聊 message on demand.
    let in_chat = sent && crate::data::is_main_topic(&m.topic_id);
    let open_topic = {
        let (view, m) = (view.clone(), m.clone());
        PopupMenuItem::new(t::MENU_OPEN_TOPIC).on_click(move |_, window, cx| {
            let Some(services) = view.upgrade().map(|v| v.read(cx).services.clone()) else {
                return;
            };
            crate::views::nav::new_topic::start_from(&services, &m, window, cx);
        })
    };
    // In the 群聊 the toolbar has 开个话题 where a 话题 has 回复, so 回复 is
    // here (a double-click on the message does the same).
    let reply = {
        let (view, m) = (view.clone(), m.clone());
        PopupMenuItem::new(t::REPLY).on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, cx| this.quote(&m, cx));
        })
    };
    let edit = {
        let (view, m) = (view.clone(), m.clone());
        PopupMenuItem::new(t::EDIT).on_click(move |_, window, cx| {
            let _ = view.update(cx, |this, cx| this.start_edit(&m, window, cx));
        })
    };
    let recall = {
        let (view, m) = (view.clone(), m.clone());
        PopupMenuItem::new(t::RECALL)
            .on_click(move |_, window, cx| confirm_recall(view.clone(), m.clone(), window, cx))
    };
    let copy_text = {
        let body = m.body.clone();
        PopupMenuItem::new(t::MENU_COPY).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(body.clone()))
        })
    };
    let copy_link = {
        let link = message_link(&m);
        PopupMenuItem::new(t::MENU_COPY_LINK).on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(link.clone()))
        })
    };
    let retry = {
        let (view, m) = (view.clone(), m.clone());
        PopupMenuItem::new(t::RETRY).on_click(move |_, _, cx| {
            let _ = view.update(cx, |this, _| this.retry(&m));
        })
    };
    // 常用设置 of the AI member who wrote it (owners only): which computer it works on,
    // without going through 团队管理.
    let quick = view.upgrade().and_then(|v| {
        let v = v.read(cx);
        let author = v.members.iter().find(|a| a.id == m.author_id)?.clone();
        crate::views::settings::bot_quick::can_open(&v.services, &author)
            .then(|| (v.services.clone(), author))
    });
    let quick = quick.map(|(services, author)| {
        let label = crate::copy::fill(
            crate::copy::settings::QUICK_MENU_NAMED,
            &[("name", crate::ui::avatar::name_beside_avatar(&author.name))],
        );
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            crate::views::settings::bot_quick::open_bot_quick(services.clone(), &author, window, cx)
        })
    });
    menu.when(in_chat && !from_toolbar, |menu| menu.item(open_topic))
        .when(in_chat, |menu| menu.item(reply))
        .when(failed, |menu| menu.item(retry))
        .when(m.deleted_at.is_none(), |menu| menu.item(copy_text))
        .when(sent, |menu| menu.item(copy_link))
        .when(can_edit || can_recall, |menu| menu.separator())
        .when(can_edit, |menu| menu.item(edit))
        .when(can_recall, |menu| menu.item(recall))
        .when_some(quick, |menu, quick| menu.separator().item(quick))
}

fn confirm_recall(
    view: WeakEntity<TimelineView>,
    message: Message,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |dialog, _, cx| {
        let dialog = crate::ui::SheetExt::sheet(dialog, cx);
        let (view, message) = (view.clone(), message.clone());
        dialog
            .title(t::RECALL_CONFIRM)
            .description(t::RECALL_CONFIRM_DETAIL)
            .show_cancel(true)
            .ok_text(t::RECALL)
            .ok_variant(ButtonVariant::Danger)
            .cancel_text(common::CANCEL)
            .on_ok(move |_, _, cx| {
                let _ = view.update(cx, |this, cx| this.recall(&message, cx));
                true
            })
    });
}

impl TimelineView {
    pub(super) fn start_edit(
        &mut self,
        message: &Message,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit(message) {
            return;
        }
        let body = message.body.clone();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .default_value(body)
        });
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = event {
                this.save_edit(cx);
            }
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        let key = model::key(message).to_string();
        if let Some(old) = self.editing.take() {
            self.remeasure_key(&old.key);
        }
        self.remeasure_key(&key);
        self.editing = Some(Editing {
            key,
            message_id: message.id.clone(),
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    pub(super) fn save_edit(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let body = editing.input.read(cx).value().trim().to_string();
        let old = self
            .messages
            .iter()
            .find(|m| model::key(m) == editing.key)
            .map(|m| m.body.clone());
        if let (Some((g, _)), Some(old)) = (&self.open, old)
            && !body.is_empty()
            && body != old.trim()
            && body.chars().count() <= crate::views::composer::MAX_BODY_CHARS
        {
            self.services.provider.edit(g, &editing.message_id, body);
        }
        self.remeasure_key(&editing.key);
        cx.notify();
    }

    pub(super) fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = self.editing.take() {
            self.remeasure_key(&editing.key);
            cx.notify();
        }
    }
}
