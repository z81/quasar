mod compose;
pub(crate) mod library;

use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{api, icons::Icon, state::{ControlState, Panel}};

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct Status {
    configured: bool,
    pub(super) ready: bool,
    state: String,
    mode: String,
    prompt: String,
    generating: bool,
    generated: usize,
    queued: usize,
    repeating: bool,
    error: Option<String>,
    current_id: Option<String>,
    current_title: Option<String>,
    current_prompt: Option<String>,
    library_version: Option<u64>,
}

impl Status {
    pub(super) fn active(&self) -> bool {
        matches!(self.state.as_str(), "playing" | "paused" | "buffering" | "preparing")
    }

    fn title(&self) -> &str {
        self.current_title.as_deref().filter(|v| !v.trim().is_empty())
            .or(self.current_prompt.as_deref().filter(|v| !v.trim().is_empty()))
            .unwrap_or(&self.prompt)
    }
}

#[derive(Clone, PartialEq)]
enum Form {
    Create,
    Style,
    Save(String),
}

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    status: Signal<Option<Status>>,
    busy: Signal<bool>,
    error: Signal<Option<String>>,
    load_error: Signal<Option<String>>,
    revision: Signal<u64>,
    form: Signal<Option<Form>>,
}

fn endpoint(duid: &str) -> String {
    format!("/devices/{}/generated-music", api::encoded(duid))
}

fn perform(state: ControlState, mut editor: Editor, body: serde_json::Value) {
    if *editor.busy.peek() { return; }
    editor.busy.set(true);
    *editor.revision.write() += 1;
    editor.error.set(None);
    let duid = state.selected.peek().clone();
    spawn(async move {
        let result = match api::mutate(state, "POST", &endpoint(&duid), Some(&body)).await {
            Ok(response) => response.json::<Status>().await
                .map_err(|_| "Непонятный ответ генератора музыки".to_owned()),
            Err(error) => Err(error),
        };
        match result {
            Ok(status) => {
                editor.status.set(Some(status));
                if matches!(body["action"].as_str(), Some("generate" | "radio" | "save" | "change_style" | "stop" | "play_track" | "play_playlist")) {
                    editor.form.set(None);
                }
            }
            Err(error) => editor.error.set(Some(error)),
        }
        editor.busy.set(false);
    });
}

#[component]
pub(super) fn GeneratedForStation(state: ControlState, duid: String, status: Signal<Option<Status>>, #[props(default)] dashboard: bool) -> Element {
    let mut editor = Editor {
        status,
        busy: use_signal(|| false),
        error: use_signal(|| None::<String>),
        load_error: use_signal(|| None::<String>),
        revision: use_signal(|| 0),
        form: use_signal(|| None),
    };
    let status_url = endpoint(&duid);
    use_future(move || {
        let url = status_url.clone();
        async move {
            loop {
                if !*editor.busy.peek() {
                    let revision = *editor.revision.peek();
                    let result = api::get::<Status>(state, &url).await;
                    if !*editor.busy.peek() && revision == *editor.revision.peek() {
                        match result {
                            Ok(status) => {
                                editor.status.set(Some(status));
                                editor.load_error.set(None);
                            }
                            Err(error) => editor.load_error.set(Some(error)),
                        }
                    }
                }
                gloo_timers::future::TimeoutFuture::new(3000).await;
            }
        }
    });
    let version = use_memo(move || status.read().as_ref().and_then(|s| s.library_version));
    let mut retry = use_signal(|| 0_u32);
    let library_duid = duid.clone();
    let collection = use_resource(move || {
        let duid = library_duid.clone();
        let enabled = version().is_some();
        let _ = retry();
        async move {
            if enabled { Some(library::load(state, &duid).await) } else { None }
        }
    });
    let loaded = collection.read().as_ref().cloned().flatten();
    let failure = (editor.error)().or_else(|| (editor.load_error)());
    let Some(snapshot) = status() else {
        return rsx! { p { class: "gm-notice", role: "status", {failure.unwrap_or_else(|| "Проверяем генератор музыки…".to_owned())} } };
    };
    if !snapshot.configured {
        return rsx! { section { class: "generated-music", aria_label: "Своя музыка",
            h2 { "Генератор музыки" }
            p { "Подключите Stable Audio в настройках сервера." }
            button { class: "qc-button", onclick: move |_| { let mut panel = state.panel; panel.set(Panel::Settings); }, "Открыть настройки" }
        } };
    }
    let active = snapshot.active();
    let has_clip = snapshot.current_id.is_some();
    let show_track = active || has_clip;
    let catalog = loaded.as_ref().and_then(|r| r.as_ref().ok());
    let saved_track = catalog.and_then(|c| c.tracks.iter().find(|t| Some(&t.id) == snapshot.current_id.as_ref()));
    let saved = saved_track.is_some();
    let track_title = saved_track.map(|t| t.title.as_str()).unwrap_or_else(|| snapshot.title());
    let clip_id = snapshot.current_id.clone().unwrap_or_default();
    let form = (editor.form)();
    let busy = (editor.busy)();
    let title = match snapshot.state.as_str() {
        "preparing" => "Готовим музыку",
        "buffering" => "Подключаем колонку",
        "paused" => "На паузе",
        "finished" => "Последний трек",
        _ if snapshot.mode == "radio" => "AI-радио",
        _ if snapshot.mode == "playlist" => "Плейлист",
        _ => "Сейчас звучит",
    };
    let radio = active && snapshot.mode == "radio";
    let previous_clip = catalog.and_then(|c| c.previous_radio_clip(snapshot.current_id.as_deref()))
        .map(|(id, saved)| (id.to_owned(), saved));
    let ready = snapshot.ready && state.can_send() && !busy;
    let stale_style = form == Some(Form::Style) && !radio;
    let show_create = form == Some(Form::Create) || !active && (form.is_none() || stale_style);
    let paused = snapshot.state == "paused";
    let transport_icon = if paused { "play" } else { "pause" };
    let transport_label = if paused { "Продолжить воспроизведение" } else { "Приостановить воспроизведение" };
    let save_icon = if saved { "check" } else { "plus" };
    let composer_key = if show_create { "create" } else { "style" };
    let error = failure.or(snapshot.error.clone());
    rsx! {
        section { class: "generated-music", aria_label: "Своя музыка",
            div { class: "gm-workspace",
            if show_track {
                section { class: "gm-now", aria_label: "Текущий трек",
                    div { class: "gm-now-heading",
                        if paused || snapshot.state == "playing" {
                            button { class: "gm-disc gm-transport", r#type: "button", aria_label: transport_label, title: transport_label,
                                disabled: busy || paused && !ready,
                                onclick: move |_| perform(state, editor, json!({"action":if paused { "resume" } else { "pause" }})),
                                Icon { name: transport_icon, size: 18 }
                            }
                        } else { div { class: "gm-disc", aria_hidden: "true" } }
                        div { class: "gm-now-meta",
                            p { class: "gm-source", "{title}" }
                            h2 { if track_title.trim().is_empty() { "Трек по описанию" } else { "{track_title}" } }
                        }
                        if active {
                            button { class: "qc-button qc-quiet gm-new", r#type: "button", title: "Создать трек или радио", aria_label: "Создать трек или радио", disabled: busy,
                                aria_expanded: show_create, onclick: move |_| editor.form.set(if show_create { None } else { Some(Form::Create) }),
                                Icon { name: "plus", size: 19 }
                            }
                        }
                    }
                    if radio && snapshot.current_prompt.as_ref().is_some_and(|p| p != &snapshot.prompt) {
                        p { class: "gm-next", "Следующий стиль · {snapshot.prompt}" }
                    } else if radio && snapshot.repeating {
                        p { class: "gm-next", "Повторяем трек, пока готовится следующий" }
                    }
                    div { class: "gm-actions",
                        if has_clip && version().is_some() {
                            button { class: "qc-button qc-primary", r#type: "button", disabled: busy || saved,
                                aria_expanded: matches!(form, Some(Form::Save(_))),
                                onclick: move |_| editor.form.set(Some(Form::Save(clip_id.clone()))),
                                Icon { name: save_icon, size: 17 }
                                if saved { "В библиотеке" } else { "Сохранить" }
                            }
                        }
                        if radio {
                            if let Some((id, false)) = previous_clip {
                                button { class: "qc-button", r#type: "button", disabled: busy,
                                    onclick: move |_| perform(state, editor, json!({"action":"save_recent","track_id":id})),
                                    Icon { name: "history", size: 16 } "Сохранить предыдущий"
                                }
                            }
                        }
                        if radio && version().is_some() {
                            button { class: "qc-button", r#type: "button", disabled: !ready, aria_expanded: form == Some(Form::Style),
                                onclick: move |_| editor.form.set(if form == Some(Form::Style) { None } else { Some(Form::Style) }),
                                Icon { name: "edit", size: 16 } "Сменить стиль"
                            }
                        }
                        if snapshot.state == "finished" && has_clip {
                            button { class: "qc-button", disabled: !ready, onclick: move |_| perform(state, editor, json!({"action":"resume"})),
                                Icon { name: "play", size: 16 } "Продолжить"
                            }
                        }
                        if active {
                            button { class: "qc-button qc-quiet", disabled: busy, onclick: move |_| perform(state, editor, json!({"action":"stop"})),
                                Icon { name: "stop", size: 16 } "Стоп"
                            }
                        }
                    }
                    if radio {
                        details { class: "gm-air-details",
                            summary { "Об эфире" }
                            p { "Создано треков: {snapshot.generated} · В очереди: {snapshot.queued}"
                                if snapshot.generating { " · Готовим следующий трек" }
                            }
                        }
                    }
                }
            }
            if let Some(Form::Save(expected)) = (editor.form)() {
                SaveTrack { key: "{expected}", state, editor, expected: expected.clone(),
                    still_current: snapshot.current_id.as_ref() == Some(&expected), initial: track_title.chars().take(100).collect::<String>() }
            }
            if show_create || (editor.form)() == Some(Form::Style) && radio {
                compose::Composer { key: "{composer_key}", state, editor,
                    change_style: !show_create, active, ready, has_library: version().is_some(),
                    initial: if show_create { String::new() } else { snapshot.prompt.clone() },
                    styles: catalog.map(|c| c.styles.clone()).unwrap_or_default() }
            }
            if let Some(error) = error { p { class: "gm-notice gm-error", role: "alert", "{error}" } }
            else if !snapshot.ready { p { class: "gm-notice", role: "status", "Stable Audio загружается…" } }
            else if !state.can_send() { p { class: "gm-notice", "Для воспроизведения подключите колонку" } }
            }
            if !dashboard && version().is_some() {
                match loaded {
                    Some(Ok(collection)) => rsx! { library::Library { state, editor, collection } },
                    Some(Err(error)) => rsx! { p { class: "gm-notice gm-error", role: "alert", "{error}" } button { class: "qc-button", onclick: move |_| retry += 1, "Загрузить библиотеку" } },
                    None => rsx! { p { class: "gm-notice", role: "status", "Загружаем библиотеку…" } },
                }
            }
        }
    }
}

#[component]
fn SaveTrack(state: ControlState, mut editor: Editor, expected: String, still_current: bool, initial: String) -> Element {
    let mut title = use_signal(|| initial);
    let valid = still_current && !title.read().trim().is_empty() && !(editor.busy)();
    rsx! {
        form { class: "gm-form", onsubmit: move |e| {
            e.prevent_default();
            if valid { perform(state, editor, json!({"action":"save","expected_id":expected,"title":title().trim()})); }
        },
            label { r#for: "gm-save-title", "Название трека" }
            input { class: "qc-input", id: "gm-save-title", maxlength: "100", autofocus: true,
                value: title, oninput: move |e| title.set(e.value()) }
            if !still_current { p { role: "status", "Трек сменился. Откройте сохранение для нового трека." } }
            div { class: "gm-actions",
                button { class: "qc-button qc-primary", r#type: "submit", disabled: !valid, "Сохранить в библиотеку" }
                button { class: "qc-button qc-quiet", r#type: "button", onclick: move |_| editor.form.set(None), "Отмена" }
            }
        }
    }
}
