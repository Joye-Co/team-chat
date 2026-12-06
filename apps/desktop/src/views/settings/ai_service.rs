//! 通用 › AI 服务 (owners only): the provider, model and API Key the server
//! uses for its own model calls (AI 话题标题). The key goes to the server
//! once and never comes back: the field shows "已设置 ····abcd" after it is
//! saved. 测试连接 tries the values in the form without saving them; 保存
//! stores them. Loading, failed and empty states per COMPLETENESS.md §2.15.

use gpui::{
    AppContext as _, Context, Entity, IntoElement, ParentElement, SharedString, Styled,
    Subscription, Window, div,
};
use gpui_component::{
    WindowExt as _,
    input::{InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
};

use super::widgets::{self, Status, answer};
use crate::{
    app::Services,
    copy::{common, fill, settings as s},
    data::{
        AiDraftProblem, AiProviderKind, AiServiceDraft, AiServiceSettings, AiTestOutcome, Change,
    },
    ui::{
        icons::Sym,
        native::{
            AlertLayout, FormRow, GroupedForm, NativeType as _, PushSize, PushStyle, SectionTitle,
            alert_button, disabled_push, native_colors, push_button,
            tokens::{icon, size, space},
        },
    },
};

/// What the last 测试连接 or 保存 did.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum AiAction {
    #[default]
    Idle,
    Testing,
    Saving,
    TestOk(u64),
    /// The provider refused: its own words, read for the cause and logged.
    TestFailed(SharedString),
    /// The test never reached the provider: already in plain words.
    TestError(SharedString),
    Saved,
    /// A field that is not right yet, or the server's refusal.
    Problem(SharedString),
    SaveFailed(SharedString),
}

impl AiAction {
    fn busy(&self) -> bool {
        matches!(self, AiAction::Testing | AiAction::Saving)
    }
}

pub fn provider_label(p: AiProviderKind) -> &'static str {
    match p {
        AiProviderKind::Deepseek => s::AI_PROVIDER_DEEPSEEK,
        AiProviderKind::Gemini => s::AI_PROVIDER_GEMINI,
        AiProviderKind::Anthropic => s::AI_PROVIDER_ANTHROPIC,
        AiProviderKind::OpenaiCompatible => s::AI_PROVIDER_COMPATIBLE,
    }
}

fn problem_text(p: AiDraftProblem, switched: bool) -> &'static str {
    match p {
        AiDraftProblem::ModelRequired => s::AI_MODEL_REQUIRED,
        AiDraftProblem::ModelInvalid => s::AI_MODEL_INVALID,
        AiDraftProblem::BaseUrlInvalid => s::AI_BASE_URL_INVALID,
        AiDraftProblem::KeyRequired if switched => s::AI_KEY_REQUIRED_SWITCH,
        AiDraftProblem::KeyRequired => s::AI_KEY_REQUIRED,
        AiDraftProblem::KeyInvalid => s::AI_KEY_INVALID,
    }
}

pub struct AiServicePanel {
    services: Services,
    /// Whether I am an owner, read when the session or the members change
    /// rather than on every frame (`session()` reads the store).
    owner: bool,
    /// What the server keeps; `None` until it is read.
    saved: Option<AiServiceSettings>,
    /// What the form last showed from the server: a late read never
    /// overwrites a draft that has moved on from it.
    shown: Option<AiServiceSettings>,
    load: Status,
    /// The provider picked in the form.
    provider: Option<AiProviderKind>,
    model: Entity<InputState>,
    base_url: Entity<InputState>,
    key: Entity<InputState>,
    action: AiAction,
    /// Which field the last problem is about (its error ring).
    problem: Option<AiDraftProblem>,
    _subscriptions: Vec<Subscription>,
}

impl AiServicePanel {
    pub fn new(services: Services, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let model = cx.new(|cx| InputState::new(window, cx).placeholder(s::AI_MODEL_PLACEHOLDER));
        let base_url =
            cx.new(|cx| InputState::new(window, cx).placeholder(s::AI_BASE_URL_PLACEHOLDER));
        let key = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder(s::AI_KEY_PLACEHOLDER)
        });
        let mut subscriptions: Vec<Subscription> = [&model, &base_url, &key]
            .into_iter()
            .map(|field| {
                cx.subscribe(field, |this: &mut Self, _, e: &InputEvent, cx| {
                    // Typing clears the answer of the last try.
                    if matches!(e, InputEvent::Change) && !this.action.busy() {
                        this.action = AiAction::Idle;
                        this.problem = None;
                        cx.notify();
                    }
                })
            })
            .collect();
        subscriptions.push(cx.subscribe_in(
            &services.hub,
            window,
            |this, _, changes: &crate::app::Changes, window, cx| {
                if changes.any(|c| matches!(c, Change::Session)) {
                    this.owner = super::i_am_owner(&this.services);
                    this.saved = None;
                    this.load = Status::Idle;
                    this.refresh(window, cx);
                } else if changes.any(|c| matches!(c, Change::Members)) {
                    let owner = super::i_am_owner(&this.services);
                    if owner != this.owner {
                        this.owner = owner;
                        cx.notify();
                    }
                }
            },
        ));
        Self {
            owner: super::i_am_owner(&services),
            services,
            saved: None,
            shown: None,
            load: Status::Idle,
            provider: None,
            model,
            base_url,
            key,
            action: AiAction::Idle,
            problem: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn saved(&self) -> Option<&AiServiceSettings> {
        self.saved.as_ref()
    }

    pub fn action(&self) -> &AiAction {
        &self.action
    }

    /// Reads the team's AI 服务 (once per window, and after a failure on 重试).
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.load.busy() || !self.owner {
            return;
        }
        self.load = Status::Busy(s::AI_LOADING.into());
        let reply = self.services.provider.ai_service();
        cx.spawn_in(window, async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(saved) => {
                        this.saved = Some(saved.clone());
                        if this.untouched(cx) {
                            this.show(&saved, window, cx);
                        } else {
                            this.update_key_placeholder(window, cx);
                        }
                        this.load = Status::Idle;
                    }
                    Err(e) => this.load = Status::from_error(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Puts the saved values in the form (call after `saved` is set); the key
    /// field stays empty.
    fn show(&mut self, saved: &AiServiceSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = Some(saved.clone());
        self.provider = saved.provider;
        let model = saved.model.clone();
        let base = saved.base_url.clone().unwrap_or_default();
        self.model
            .update(cx, |st, cx| st.set_value(model, window, cx));
        self.base_url
            .update(cx, |st, cx| st.set_value(base, window, cx));
        self.key
            .update(cx, |st, cx| st.set_value(String::new(), window, cx));
        self.update_key_placeholder(window, cx);
    }

    /// The form still holds what it last showed (nothing, before the first
    /// read): nobody has picked a provider or typed.
    fn untouched(&self, cx: &Context<Self>) -> bool {
        let shown = self.shown.clone().unwrap_or_default();
        self.provider == shown.provider
            && self.model.read(cx).value().as_ref() == shown.model.as_str()
            && self.base_url.read(cx).value().as_ref() == shown.base_url.as_deref().unwrap_or("")
            && self.key.read(cx).value().is_empty()
    }

    /// "已设置 ····abcd" while the saved key still applies, else 粘贴 API Key.
    fn update_key_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text: SharedString = match self.kept_hint() {
            Some(hint) => fill(s::AI_KEY_SET, &[("hint", &hint)]).into(),
            None => s::AI_KEY_PLACEHOLDER.into(),
        };
        self.key
            .update(cx, |st, cx| st.set_placeholder(text, window, cx));
    }

    /// The saved key's hint when the picked provider is the saved one.
    fn kept_hint(&self) -> Option<String> {
        let saved = self.saved.as_ref()?;
        (saved.provider.is_some() && saved.provider == self.provider)
            .then(|| saved.key_hint.clone())
            .flatten()
    }

    /// Self-tests: types into the model, 接口地址 and key fields.
    pub fn fill_for_test(
        &mut self,
        model: &str,
        base_url: &str,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (state, text) in [
            (&self.model, model),
            (&self.base_url, base_url),
            (&self.key, key),
        ] {
            let text = text.to_string();
            state.update(cx, |st, cx| st.set_value(text, window, cx));
        }
    }

    pub fn pick(&mut self, p: AiProviderKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.provider == Some(p) {
            return;
        }
        // The suggested model of the new provider, unless it is the saved one.
        let model = match &self.saved {
            Some(saved) if saved.provider == Some(p) => saved.model.clone(),
            _ => p.default_model().to_string(),
        };
        self.provider = Some(p);
        self.model
            .update(cx, |st, cx| st.set_value(model, window, cx));
        self.action = AiAction::Idle;
        self.problem = None;
        self.update_key_placeholder(window, cx);
        cx.notify();
    }

    /// The form as a draft, or the first problem in it.
    fn draft(&self, cx: &Context<Self>) -> Result<AiServiceDraft, (AiDraftProblem, bool)> {
        let provider = self.provider.unwrap_or(AiProviderKind::Deepseek);
        let key = self.key.read(cx).value().trim().to_string();
        let base = self.base_url.read(cx).value().trim().to_string();
        let draft = AiServiceDraft {
            provider,
            model: self.model.read(cx).value().trim().to_string(),
            base_url: (!base.is_empty()).then_some(base),
            api_key: (!key.is_empty()).then_some(key),
        };
        let saved = self.saved.clone().unwrap_or_default();
        let switched = saved.key_hint.is_some() && saved.provider != Some(provider);
        draft
            .check(&saved)
            .map(|()| draft)
            .map_err(|p| (p, switched))
    }

    fn checked(&mut self, cx: &mut Context<Self>) -> Option<AiServiceDraft> {
        match self.draft(cx) {
            Ok(d) => Some(d),
            Err((p, switched)) => {
                self.problem = Some(p);
                self.action = AiAction::Problem(problem_text(p, switched).into());
                cx.notify();
                None
            }
        }
    }

    pub fn test(&mut self, cx: &mut Context<Self>) {
        if self.action.busy() || self.provider.is_none() {
            return;
        }
        let Some(draft) = self.checked(cx) else {
            return;
        };
        self.action = AiAction::Testing;
        cx.notify();
        let reply = self.services.provider.test_ai_service(draft);
        cx.spawn(async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update(cx, |this, cx| {
                this.action = match result {
                    Ok(AiTestOutcome::Ok { latency_ms }) => AiAction::TestOk(latency_ms),
                    Ok(AiTestOutcome::Failed(e)) => {
                        let detail = chat_core::diagnostics::redact(&e);
                        tracing::warn!(%detail, "AI service test refused");
                        AiAction::TestFailed(e.into())
                    }
                    Err(e) => AiAction::TestError(widgets::error_text(e).into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.action.busy() || self.provider.is_none() {
            return;
        }
        let Some(draft) = self.checked(cx) else {
            return;
        };
        // The provider just refused this draft: replacing a working service
        // with it is asked first. A test that never reached it says nothing.
        let replaces = self.saved.as_ref().is_some_and(|x| x.provider.is_some());
        if replaces && matches!(self.action, AiAction::TestFailed(_)) {
            self.confirm_untested(draft, window, cx);
            return;
        }
        self.commit(draft, window, cx);
    }

    /// The alert before a draft the provider refused replaces the saved service.
    fn confirm_untested(
        &mut self,
        draft: AiServiceDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity();
        widgets::open_alert(window, cx, move |_, cx| {
            let (panel, draft) = (panel.clone(), draft.clone());
            AlertLayout::new(s::AI_SAVE_UNTESTED_TITLE)
                .icon(widgets::app_icon(cx))
                .message(s::AI_SAVE_UNTESTED_BODY)
                .buttons([
                    alert_button(
                        "ai-save-untested-ok",
                        s::AI_SAVE_UNTESTED_OK,
                        PushStyle::Default,
                        false,
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        panel.update(cx, |this, cx| this.commit(draft.clone(), window, cx));
                    }),
                    alert_button(
                        "ai-save-untested-cancel",
                        common::CANCEL,
                        PushStyle::Outline,
                        false,
                        cx,
                    )
                    .on_click(|_, window, cx| window.close_dialog(cx)),
                ])
                .into_any_element()
        });
    }

    /// Sends the draft to the server.
    fn commit(&mut self, draft: AiServiceDraft, window: &mut Window, cx: &mut Context<Self>) {
        self.action = AiAction::Saving;
        cx.notify();
        let reply = self.services.provider.set_ai_service(draft);
        cx.spawn_in(window, async move |this, cx| {
            let result = answer(reply).await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(saved) => {
                        this.saved = Some(saved.clone());
                        this.show(&saved, window, cx);
                        this.action = AiAction::Saved;
                    }
                    Err(e) => this.action = AiAction::SaveFailed(widgets::error_text(e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The line or Alert under the group: the answer of the last try.
    fn answer_row(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let quiet = |t: SharedString| Some(widgets::quiet(t, cx).into_any_element());
        // A try that worked is a status: the mark and the words (F1).
        let k = native_colors(cx);
        let done = |t: SharedString| {
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S6)
                    .n_body()
                    .text_color(k.label)
                    .child(crate::ui::icons::icon(Sym::Done, icon::MD, k.green))
                    .child(t)
                    .into_any_element(),
            )
        };
        match &self.action {
            AiAction::Idle => None,
            AiAction::Testing => quiet(s::AI_TESTING.into()),
            AiAction::Saving => quiet(s::AI_SAVING.into()),
            AiAction::TestOk(ms) => done(fill(s::AI_TEST_OK, &[("ms", &ms.to_string())]).into()),
            AiAction::Saved => done(s::AI_SAVED.into()),
            AiAction::Problem(t) => {
                Some(crate::ui::native::sheet_status_error(t.clone(), cx).into_any_element())
            }
            // The cause and the next step in plain words; the provider's own
            // words go to the log.
            AiAction::TestFailed(t) => Some(widgets::failed_alert(
                "ai-test-failed",
                s::AI_TEST_FAILED,
                Some(
                    test_failure_cause(t)
                        .unwrap_or(s::AI_TEST_FAILED_OTHER)
                        .into(),
                ),
                None,
                cx,
            )),
            AiAction::TestError(t) => Some(widgets::failed_alert(
                "ai-test-failed",
                s::AI_TEST_FAILED,
                Some(t.clone()),
                None,
                cx,
            )),
            AiAction::SaveFailed(t) => Some(widgets::failed_alert(
                "ai-save-failed",
                s::AI_SAVE_FAILED,
                Some(t.clone()),
                None,
                cx,
            )),
        }
    }

    /// What the team's model does (模 1.2): each use with what it does, and how it reads now —
    /// 开启 when the AI 服务 is set up, else what happens without it.
    pub fn uses(configured: bool) -> [(&'static str, &'static str, &'static str); 4] {
        let state = |off: &'static str| if configured { s::AI_USE_ON } else { off };
        [
            (
                s::AI_USE_FRONT,
                s::AI_USE_FRONT_DETAIL,
                state(s::AI_USE_FRONT_OFF),
            ),
            (
                s::AI_USE_TITLES,
                s::AI_USE_TITLES_DETAIL,
                state(s::AI_USE_TITLES_OFF),
            ),
            (
                s::AI_USE_SUMMARY,
                s::AI_USE_SUMMARY_DETAIL,
                state(s::AI_USE_SUMMARY_OFF),
            ),
            (
                s::AI_USE_MEMORY,
                s::AI_USE_MEMORY_DETAIL,
                state(s::AI_USE_MEMORY_OFF),
            ),
        ]
    }

    /// The section; `None` for a member who is not an owner.
    pub fn section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.owner {
            return None;
        }
        if self.saved.is_none() && matches!(self.load, Status::Idle) {
            self.refresh(window, cx);
        }
        // Set up, the four are on: no promise of what setting it up will do.
        let header = SectionTitle::new(s::SECTION_AI).description(
            if self.saved.as_ref().is_some_and(|x| x.provider.is_some()) {
                s::SECTION_AI_HINT_ON
            } else {
                s::SECTION_AI_HINT
            },
        );
        let Some(saved) = self.saved.clone() else {
            let body = match &self.load {
                Status::Failed(t) => widgets::failed_alert(
                    "ai-load-failed",
                    s::AI_LOAD_FAILED,
                    Some(t.clone()),
                    Some(
                        widgets::retry_button("ai-retry", cx)
                            .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
                    ),
                    cx,
                ),
                _ => GroupedForm::new()
                    .row(widgets::list_loading("ai-loading", 3, false, cx))
                    .into_any_element(),
            };
            return Some(widgets::section(header, body));
        };
        let busy = self.action.busy();
        let panel = cx.entity();
        let current = self.provider;
        let select = disabled_push(
            widgets::popup_fixed(
                "ai-provider",
                current.map_or(s::AI_PROVIDER_PICK, provider_label),
                size::SELECT_WIDTH,
                window,
                cx,
            ),
            busy,
            cx,
        )
        .dropdown_menu(move |menu, _, _| {
            AiProviderKind::ALL.into_iter().fold(menu, |menu, p| {
                let panel = panel.clone();
                menu.item(
                    PopupMenuItem::new(provider_label(p))
                        .checked(current == Some(p))
                        .on_click(move |_, window, cx| {
                            panel.update(cx, |this, cx| this.pick(p, window, cx))
                        }),
                )
            })
        });
        let bad = |p: AiDraftProblem| self.problem == Some(p);
        let field = |id: &'static str, state: &Entity<InputState>, error: bool| {
            crate::ui::native::NativeTextField::new(id, state)
                .width(size::SETTINGS_FIELD_WIDTH)
                .disabled(busy)
                .error(error)
        };
        let mut group = GroupedForm::new().row(FormRow::new(s::AI_PROVIDER).control(select));
        if let Some(p) = current {
            group = group.row(FormRow::new(s::AI_MODEL).control(field(
                "ai-model",
                &self.model,
                bad(AiDraftProblem::ModelRequired) || bad(AiDraftProblem::ModelInvalid),
            )));
            if p.needs_base_url() {
                group = group.row(FormRow::new(s::AI_BASE_URL).control(field(
                    "ai-base-url",
                    &self.base_url,
                    bad(AiDraftProblem::BaseUrlInvalid),
                )));
            }
            // The provider refused the key: the Alert blames this field.
            let key_refused = matches!(
                &self.action,
                AiAction::TestFailed(t) if test_failure_cause(t) == Some(s::AI_TEST_FAILED_KEY)
            );
            let key_detail = if self.kept_hint().is_some() {
                s::AI_KEY_KEEP_HINT
            } else {
                s::AI_KEY_NEW_HINT
            };
            group = group.row(
                FormRow::new(s::AI_KEY)
                    .detail(key_detail)
                    .min_height(crate::ui::native::tokens::height::FORM_ROW_TWO)
                    .control(field(
                        "ai-key",
                        &self.key,
                        bad(AiDraftProblem::KeyRequired)
                            || bad(AiDraftProblem::KeyInvalid)
                            || key_refused,
                    )),
            );
        }
        let testing = self.action == AiAction::Testing;
        let saving = self.action == AiAction::Saving;
        let no_provider = current.is_none();
        // After a refusal saving is not the next step: the button steps back.
        let save_style = if matches!(self.action, AiAction::TestFailed(_)) {
            PushStyle::Outline
        } else {
            PushStyle::Default
        };
        let buttons = div()
            .w_full()
            .flex()
            .justify_end()
            .gap(space::S8)
            .child(
                disabled_push(
                    push_button(
                        "ai-test",
                        s::AI_TEST,
                        PushStyle::Outline,
                        PushSize::Regular,
                        cx,
                    ),
                    no_provider || busy,
                    cx,
                )
                .loading(testing)
                .on_click(cx.listener(|this, _, _, cx| this.test(cx))),
            )
            .child(
                disabled_push(
                    push_button("ai-save", s::AI_SAVE, save_style, PushSize::Regular, cx),
                    no_provider || busy,
                    cx,
                )
                .loading(saving)
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            );
        let configured = saved.provider.is_some();
        let empty =
            (!configured && self.action == AiAction::Idle).then(|| widgets::quiet(s::AI_EMPTY, cx));
        let uses_form = Self::uses(configured).into_iter().fold(
            GroupedForm::new(),
            |form, (label, detail, state)| {
                form.row(
                    FormRow::new(label)
                        .detail(detail)
                        .min_height(crate::ui::native::tokens::height::FORM_ROW_TWO)
                        .control(widgets::row_value(state, cx)),
                )
            },
        );
        Some(widgets::section(
            header,
            div()
                .w_full()
                .flex()
                .flex_col()
                // The buttons belong to the form over them (12); the list
                // of uses is the next block (24).
                .gap(space::S24)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(space::S12)
                        .child(group)
                        .children(empty)
                        .children(self.answer_row(cx))
                        .child(buttons),
                )
                // Set up, the four are on: a state, not a promise.
                .child(widgets::section(
                    if configured {
                        SectionTitle::new(s::AI_USES_ON)
                    } else {
                        SectionTitle::new(s::AI_USES_TITLE).description(s::AI_USES)
                    },
                    uses_form,
                )),
        ))
    }
}

/// What a failed 测试连接 most likely means, from the status the provider
/// answered with (`401 …`) or the words of a network failure; `None` leaves
/// the provider's words alone.
pub fn test_failure_cause(text: &str) -> Option<&'static str> {
    let status = text
        .split_whitespace()
        .next()
        .filter(|w| w.len() == 3)
        .and_then(|w| w.parse::<u16>().ok());
    match status {
        Some(401 | 403) => Some(s::AI_TEST_FAILED_KEY),
        Some(404) => Some(s::AI_TEST_FAILED_NOT_FOUND),
        Some(408 | 502 | 503 | 504) => Some(s::AI_TEST_FAILED_UNREACHABLE),
        Some(_) => None,
        None => {
            let lower = text.to_lowercase();
            ["timeout", "timed out", "network", "connect", "dns"]
                .iter()
                .any(|w| lower.contains(w))
                .then_some(s::AI_TEST_FAILED_UNREACHABLE)
        }
    }
}

impl gpui::Render for AiServicePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.section(window, cx).unwrap_or_else(div)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_test_names_its_cause() {
        assert_eq!(
            test_failure_cause("401 Authentication Fails (auth header format)"),
            Some(s::AI_TEST_FAILED_KEY)
        );
        assert_eq!(
            test_failure_cause("404 model not found"),
            Some(s::AI_TEST_FAILED_NOT_FOUND)
        );
        assert_eq!(
            test_failure_cause("Connection timed out"),
            Some(s::AI_TEST_FAILED_UNREACHABLE)
        );
        // A status with no plain cause keeps the provider's words.
        assert_eq!(test_failure_cause("429 rate limited"), None);
        assert_eq!(test_failure_cause("出了点问题"), None);
    }

    /// Set up, every use says 开启; not set up, each says what happens without it.
    #[test]
    fn the_uses_say_what_is_on_and_what_is_missing() {
        assert!(
            AiServicePanel::uses(true)
                .iter()
                .all(|(_, _, state)| *state == s::AI_USE_ON)
        );
        let off = AiServicePanel::uses(false);
        assert!(off.iter().all(|(_, _, state)| *state != s::AI_USE_ON));
        assert_eq!(off[0].2, s::AI_USE_FRONT_OFF);
        assert_eq!(off[3].2, s::AI_USE_MEMORY_OFF);
    }
}
