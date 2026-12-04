//! The native composer of the 话题 and 群 pages (NATIVE.md §9.2, Messages
//! and Codex): a 28 pt `plus` circle outside the field with a menu (文件…,
//! 图片…, 截图); the field, radius 18, at least 36 pt tall and growing to
//! eight lines, on `content` with a 0.5 pt `separator` edge in light and on
//! `fill` in dark; a 24 pt `accent` send circle with `arrow.up` inside the
//! field, shown only when there is something to send. No @ button: typing
//! `@` opens the member pop-up.

use gpui::{
    AnyElement, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    SharedString, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    Sizable as _,
    button::Button,
    input::Textarea,
    menu::{DropdownMenu as _, PopupMenuItem},
};

use super::ComposerView;
use crate::{
    copy::{composer as cc, fill, topic_rail as c},
    data::NewFile,
    theme::{Type as _, space},
    ui::{
        self, Sym,
        native::{NativeType as _, native_colors},
        sf_symbols::Sf,
    },
};

/// The `plus` circle and the send circle (NATIVE.md §9.2).
const ADD: gpui::Pixels = px(28.);
const SEND: gpui::Pixels = px(24.);
/// The field: radius 18, at least 36 pt tall.
const FIELD_RADIUS: gpui::Pixels = px(18.);
const FIELD_MIN: gpui::Pixels = px(36.);
/// Text inset: 14 pt to the text; gpui-component's `Textarea` keeps 4 pt.
const FIELD_PAD: gpui::Pixels = px(10.);

/// Image files the 图片… item keeps.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "heic", "webp", "tiff", "bmp"];

impl ComposerView {
    /// 图片…: the system open panel, keeping image files.
    fn pick_images(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(c::ATTACH_MORE.into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let files = paths
                    .into_iter()
                    .filter(|p| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e.to_lowercase().as_str()))
                    })
                    .map(NewFile::Path)
                    .collect();
                let _ = this.update(cx, |this, cx| this.attach(files, cx));
            }
        })
        .detach();
    }

    /// 截图 on Windows: the system's snipping overlay (`ms-screenclip:`, the one
    /// Win+Shift+S opens). It has no output file: the picture goes to the
    /// clipboard. The composer takes the picture of this snip and no other
    /// ([`crate::ui::clipboard::SnipWait`]): only a picture that reached the
    /// clipboard after the click, and only until the overlay is gone. A second
    /// click starts over, so one snip never becomes two chips.
    #[cfg(target_os = "windows")]
    fn take_screenshot(&mut self, cx: &mut Context<Self>) {
        use crate::ui::clipboard::{
            Snip, SnipWait,
            windows::{app_in_front, sequence},
        };
        const POLL: std::time::Duration = std::time::Duration::from_millis(250);
        self.snip += 1;
        let mine = self.snip;
        let before = sequence();
        cx.open_url("ms-screenclip:");
        cx.spawn(async move |this, cx| {
            let mut wait = SnipWait::new(std::time::Instant::now());
            let mut seen = before;
            loop {
                cx.background_executor().timer(POLL).await;
                // A newer click took over, or the composer is gone.
                if !this
                    .update(cx, |this, _| this.snip == mine)
                    .unwrap_or(false)
                {
                    return;
                }
                let now = sequence();
                let picture = if now != seen {
                    seen = now;
                    cx.update(|cx| {
                        cx.read_from_clipboard().and_then(|item| {
                            item.entries().iter().find_map(|entry| match entry {
                                gpui::ClipboardEntry::Image(image) => {
                                    Some(super::clipboard_image(image))
                                }
                                _ => None,
                            })
                        })
                    })
                } else {
                    None
                };
                match wait.step(std::time::Instant::now(), app_in_front(), picture.is_some()) {
                    Snip::Wait => {}
                    Snip::Stop => return,
                    Snip::Take => {
                        if let Some(picture) = picture {
                            let _ = this.update(cx, |this, cx| this.attach(vec![picture], cx));
                        }
                        return;
                    }
                }
            }
        })
        .detach();
    }

    /// 截图: the system's interactive screenshot (`screencapture -i`); the
    /// picture becomes a chip when the person took one.
    #[cfg(not(target_os = "windows"))]
    fn take_screenshot(&mut self, cx: &mut Context<Self>) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!("composer-shot-{stamp}.png"));
        let shot = path.clone();
        let task = cx.background_executor().spawn(async move {
            std::process::Command::new("/usr/sbin/screencapture")
                .arg("-i")
                .arg("-x")
                .arg(&shot)
                .status()
                .is_ok_and(|s| s.success())
                && shot.exists()
        });
        cx.spawn(async move |this, cx| {
            if task.await {
                let _ = this.update(cx, |this, cx| this.attach(vec![NewFile::Path(path)], cx));
            }
        })
        .detach();
    }

    /// The attach button and its menu: a 28 ghost icon button inside the
    /// composer frame (COMPLETENESS.md §2.17, F28).
    fn native_add(&self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let b = ui::native::icon_button(
            "composer-add",
            Sf::Plus,
            c::ATTACH_MORE,
            ui::native::IconSize::Small,
            window,
            cx,
        )
        .debug_selector(|| "composer-add".into());
        ui::native::disabled_push(b, !enabled, cx)
            .dropdown_menu(move |menu, _, _| {
                let (a, b, s) = (view.clone(), view.clone(), view.clone());
                menu.item(
                    PopupMenuItem::new(c::ATTACH_FILE).on_click(move |_, _, cx| {
                        let _ = a.update(cx, |this, cx| this.pick_files(cx));
                    }),
                )
                .item(
                    PopupMenuItem::new(c::ATTACH_IMAGE).on_click(move |_, _, cx| {
                        let _ = b.update(cx, |this, cx| this.pick_images(cx));
                    }),
                )
                .item(
                    PopupMenuItem::new(c::ATTACH_SCREENSHOT).on_click(move |_, _, cx| {
                        let _ = s.update(cx, |this, cx| this.take_screenshot(cx));
                    }),
                )
            })
            .into_any_element()
    }

    /// The mention button: a 28 ghost icon button that types `@`.
    fn native_mention(&self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) -> Button {
        let b = ui::native::icon_button(
            "composer-mention",
            Sym::Mention,
            cc::MENTION,
            ui::native::IconSize::Small,
            window,
            cx,
        )
        .debug_selector(|| "composer-mention".into())
        .on_click(cx.listener(|this, _, window, cx| this.insert_text("@", window, cx)));
        ui::native::disabled_push(b, !enabled, cx)
    }

    /// Send (§2.17): a primary sm icon button with `arrow.up` (`checkmark`
    /// while editing), at 50 % until there is something to send.
    fn native_send(
        &self,
        editing: bool,
        ready: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let b = ui::native::icon_button_styled(
            "send",
            if editing { Sym::Check } else { Sym::ArrowUp },
            if editing {
                crate::copy::common::SAVE
            } else {
                c::SEND
            },
            ui::native::PushStyle::Default,
            ui::native::IconSize::Small,
            window,
            cx,
        )
        .debug_selector(|| "composer-send".into())
        .when(ready, |b| {
            b.on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        });
        ui::native::disabled_push(b, !ready, cx)
    }

    /// The native composer. `group` is the 群 page's (starts a 话题).
    pub(super) fn render_native(
        &mut self,
        group: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let k = native_colors(cx);
        let enabled = self.key.is_some();
        let editing = self.editing.is_some();
        let new_topic = !editing && group;

        let mut above: Vec<AnyElement> = Vec::new();
        if editing {
            above.push(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .n_callout()
                    .child(div().text_color(k.label).child(cc::EDITING))
                    .child(
                        ui::native::borderless_text("cancel-edit", crate::copy::common::CANCEL, cx)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.cancel_edit(window, cx)),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(title) = new_topic
            .then(|| super::model::topic_title(&self.last_text))
            .flatten()
        {
            above.push(
                div()
                    .n_callout()
                    .text_color(k.secondary)
                    .one_line()
                    .child(fill(cc::NEW_TOPIC_TITLE, &[("title", &title)]))
                    .into_any_element(),
            );
        }
        let mut chips: Vec<AnyElement> = Vec::new();
        if !editing {
            if let Some(q) = self.quote.clone() {
                chips.push(
                    self.render_chip(
                        "quote-remove".into(),
                        Sym::Quote,
                        q.text,
                        |this, cx| this.remove_quote(cx),
                        cx,
                    )
                    .into_any_element(),
                );
            }
            // §2.17: at most 2 rows of reference chips, the rest fold into "+N". The
            // fold counts the rows the chips take in the row's painted width, so chips
            // that fit in two rows all show; before the first paint it is the fixed 3.
            let ref_labels: Vec<String> = self.refs.iter().map(|r| r.input.label.clone()).collect();
            let room = self.chips_room.get();
            let ref_chips = self.render_refs(cx);
            chips.extend(if room > 0. && chips.is_empty() {
                use crate::views::refs::chips as rc;
                let provider = self.services.provider.clone();
                let widths: Vec<f32> = self
                    .refs
                    .iter()
                    .map(|r| rc::chip_width(r, rc::updated(r, &provider)))
                    .collect();
                let shown = rc::shown_in_two_rows(&widths, room, f32::from(space::S6));
                rc::capped_at(ref_chips, &ref_labels, shown)
            } else {
                crate::views::refs::chips::capped(ref_chips, &ref_labels)
            });
            // Images show as thumbnails in one row (above the chips); other files as chips.
            let images: Vec<_> = self.files.iter().filter(|f| f.is_image).cloned().collect();
            if !images.is_empty() {
                above.push(self.render_image_thumbs(images, cx));
            }
            for file in self.files.clone().into_iter().filter(|f| !f.is_image) {
                let id = file.id.clone();
                chips.push(
                    self.render_chip(
                        ElementId::Name(SharedString::from(format!("file-remove-{}", file.id))),
                        Sym::Attach,
                        file.name,
                        move |this, cx| this.remove_file(&id, cx),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
        let has_chips = !chips.is_empty();
        if has_chips {
            let room = self.chips_room.clone();
            above.push(
                div()
                    .relative()
                    .flex()
                    .flex_wrap()
                    .gap(space::S6)
                    // Measures the row for the fold above; a new width draws again.
                    .child(
                        gpui::canvas(
                            move |bounds, window, _| {
                                let w = f32::from(bounds.size.width);
                                if (room.get() - w).abs() > 0.5 {
                                    room.set(w);
                                    window.request_animation_frame();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h_0(),
                    )
                    .children(chips)
                    .into_any_element(),
            );
        }
        // An error line (D14: red is never the only carrier): the destructive
        // x-circle in red, the words in foreground.
        let error_line = |text: SharedString| {
            div()
                .flex()
                .items_start()
                .gap(space::S4)
                .n_callout()
                .text_color(k.label)
                .child(
                    div()
                        .flex_none()
                        .h(ui::native::tokens::text::CALLOUT.1)
                        .flex()
                        .items_center()
                        .child(ui::icons::icon(
                            Sym::Failed,
                            ui::native::tokens::icon::SM,
                            k.red,
                        )),
                )
                .child(div().flex_1().min_w_0().child(text))
        };
        if self.too_long {
            above.push(error_line(cc::TOO_LONG.into()).into_any_element());
        }
        for line in &self.rejected {
            above.push(error_line(line.clone().into()).into_any_element());
        }
        // Usable: 按顺序做 (design-relay §3.6): a hint muted, a refusal as an
        // error line.
        let relay_line = self.cached_relay_line();
        // The draft starts an order: Send does that, it is not a note to the
        // member at work.
        let starts_order = relay_line.as_ref().is_some_and(|l| l.order);
        if let Some(line) = relay_line {
            above.push(if line.error {
                error_line(line.text.into())
                    .id("composer-relay-line")
                    .into_any_element()
            } else {
                div()
                    .id("composer-relay-line")
                    .n_callout()
                    .text_color(k.secondary)
                    .child(line.text)
                    .into_any_element()
            });
        }

        let has_text = !self.last_text.trim().is_empty() || has_chips;
        let send = self.native_send(editing, has_text && enabled, window, cx);
        let mention = (!editing).then(|| self.native_mention(enabled, window, cx));
        let editor = ui::placeholder_input(
            Textarea::new(&self.input)
                .appearance(false)
                .xsmall()
                .p_0()
                .n_message()
                .disabled(!enabled),
            window,
            cx,
        );
        // The composer hint (12 muted, §2.17): offline, messages wait for
        // the connection (§2.15); else who reads it next. It sits in the
        // tool row, so the frame stays 16 above the window bottom.
        let offline = !matches!(
            self.services.provider.connection(),
            crate::data::ConnectionState::Online
        );
        let hint = if editing {
            None
        } else if offline {
            Some(cc::QUEUED_WHEN_ONLINE.to_string())
        } else if group {
            self.services
                .provider
                .side_chat_default_member()
                .map(|id| crate::views::shell::member_name(&self.services, &id))
                .filter(|n| !n.is_empty())
                .map(|name| {
                    fill(
                        crate::copy::group_page::GROUP_PAGE_COMPOSER_HINT,
                        &[("name", &name)],
                    )
                })
        } else if starts_order {
            None
        } else {
            self.working
                .as_ref()
                .map(|name| fill(c::COMPOSER_NEXT_STEP, &[("name", name)]))
        };
        let add = self.native_add(enabled && !editing, window, cx);
        // §2.17: one frame, radius 10, a 1 px border, shadow xs, p 8: the
        // text, then a row with the ghost tools at the left and Send at the
        // right.
        let field = div()
            .id("composer-box")
            .debug_selector(|| "composer-box".into())
            .w_full()
            .rounded(ui::native::tokens::radius::CONTAINER)
            .bg(k.content)
            .border_1()
            .border_color(k.separator)
            .shadow(ui::native::tokens::shadow::xs())
            .when(enabled, |el| el.cursor_text())
            // The whole frame is the field: a press anywhere in it (padding,
            // the lines above, the hint) puts the caret in the text.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    if enabled {
                        this.input_focus(cx).focus(window, cx);
                        cx.notify();
                    }
                }),
            )
            .p(space::S8)
            .flex()
            .flex_col()
            .gap(space::S8)
            .when(!above.is_empty(), |el| {
                el.child(
                    div()
                        // The lines above the field share the text's left edge:
                        // the editor's S4 and the 4 pt the Textarea keeps inside.
                        .px(space::S8)
                        .flex()
                        .flex_col()
                        .gap(space::S6)
                        .children(above),
                )
            })
            .child(
                div()
                    .debug_selector(|| "composer-editor".into())
                    .w_full()
                    .px(space::S4)
                    .text_color(k.label)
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
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    // The tools keep their own press: it must not reach the frame.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(add)
                            .children(mention),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .pl(space::S4)
                            .n_footnote()
                            .text_color(k.secondary)
                            .one_line()
                            .children(hint),
                    )
                    .child(
                        div()
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(send),
                    ),
            );

        let anchor = self.anchor.clone();
        div()
            .id("composer")
            .flex_none()
            .w_full()
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, _, cx| {
                    this.on_drop_paths(paths, cx)
                }),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(field)
                    .child(
                        gpui::canvas(
                            move |bounds, window, cx| {
                                anchor.set(bounds);
                                super::floor_painted(bounds.top(), window, cx);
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
                    .children(self.render_mentions(window, cx)),
            )
            .into_any_element()
    }
}

thread_local! {
    /// Decoded clipboard pictures of the composer, by pending file id (the bytes would be
    /// hashed again every frame otherwise).
    static PASTED: std::cell::RefCell<std::collections::HashMap<String, std::sync::Arc<gpui::Image>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

impl ComposerView {
    /// The images not sent yet, as square thumbnails with a remove button on each (Messages,
    /// Slack): what is going out is seen, not only named.
    fn render_image_thumbs(
        &self,
        images: Vec<crate::data::PendingFile>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use crate::ui::native::tokens::{gallery, radius};
        use gpui::img;
        let k = native_colors(cx);
        let side = gallery::DRAFT_THUMB;
        let live: std::collections::HashSet<String> = images.iter().map(|f| f.id.clone()).collect();
        PASTED.with_borrow_mut(|m| m.retain(|id, _| live.contains(id)));
        let thumbs = images.into_iter().map(|file| {
            let picture = match &file.source {
                NewFile::Path(path) => img(path.clone()),
                NewFile::Image { mime, bytes, .. } => {
                    let image = PASTED.with_borrow_mut(|m| {
                        m.entry(file.id.clone())
                            .or_insert_with(|| {
                                std::sync::Arc::new(gpui::Image::from_bytes(
                                    gpui::ImageFormat::from_mime_type(mime)
                                        .unwrap_or(gpui::ImageFormat::Png),
                                    bytes.to_vec(),
                                ))
                            })
                            .clone()
                    });
                    img(image)
                }
            };
            let id = file.id.clone();
            let remove = ui::native::over_image_button(
                ElementId::Name(SharedString::from(format!("image-remove-{}", file.id))),
                Sym::Close,
                crate::copy::files::DRAFT_IMAGE_REMOVE,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.remove_file(&id, cx)));
            draft_thumb(picture, side)
                .id(ElementId::Name(SharedString::from(format!(
                    "image-draft-{}",
                    file.id
                ))))
                .rounded(radius::ITEM)
                .border_1()
                .border_color(k.separator)
                .bg(k.fill)
                .child(div().absolute().top(px(-6.)).right(px(-6.)).child(remove))
        });
        div()
            .flex()
            .flex_wrap()
            .gap(space::S8)
            .pt(px(6.))
            .pr(px(6.))
            .children(thumbs)
            .into_any_element()
    }
}

/// One draft picture in its square, without the remove button: the picture fills the square
/// and is cropped to it from the middle. It lies on the square's edges: in the square's flow
/// its height came from its own proportions, and a tall screenshot ran out under the composer.
pub(super) fn draft_thumb(picture: gpui::Img, side: gpui::Pixels) -> gpui::Div {
    use crate::ui::native::tokens::radius;
    use gpui::{ObjectFit, StyledImage as _};
    div().relative().flex_none().size(side).child(
        picture
            .absolute()
            .inset_0()
            .size_full()
            .rounded(radius::ITEM)
            .object_fit(ObjectFit::Cover),
    )
}
