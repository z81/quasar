use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{api, icons::Icon, state::ControlState};

const URL: &str = "/settings/tts-library";

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Library {
    configured: bool,
    scope: String,
    active: bool,
    default_voice: String,
    revision: u64,
    voices: Vec<Voice>,
    warning: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
struct Voice {
    id: String,
    name: Option<String>,
    style: Option<String>,
    available: bool,
    recent: Option<usize>,
}

impl Voice {
    fn label(&self) -> &str {
        self.name
            .as_deref()
            .or(self.style.as_deref())
            .unwrap_or(&self.id)
    }
}

#[component]
pub(super) fn VoiceLibrary(state: ControlState) -> Element {
    let mut response = use_resource(move || api::get::<Library>(state, URL));
    rsx! {
        section { class: "card settings-card qc-form",
            div { class: "card-heading", h2 { "Голоса озвучки" }
                button { class: "qc-button qc-quiet", r#type: "button", onclick: move |_| response.restart(), Icon { name: "refresh", size: 16 } "Обновить" }
            }
            match response().as_ref() {
                None => rsx! { p { class: "settings-intro", role: "status", "Загружаем голоса…" } },
                Some(Err(error)) => rsx! { p { class: "form-feedback failure", role: "alert", "{error}" } },
                Some(Ok(library)) if !library.configured => rsx! {
                    p { class: "settings-intro", "Укажите адрес локального сервера Qwen3 в настройках синтеза речи." }
                },
                Some(Ok(library)) => rsx! {
                    if let Some(warning) = &library.warning { p { class: "form-feedback failure", role: "status", "{warning}" } }
                    if library.voices.is_empty() {
                        if library.warning.is_none() {
                            p { class: "settings-intro", "На сервере пока нет голосов. Попросите Алису говорить другим голосом, затем обновите список." }
                        }
                    } else {
                        VoicePicker { state, response, library: library.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn VoicePicker(
    state: ControlState,
    response: Resource<Result<Library, String>>,
    library: Library,
) -> Element {
    let mut selected = use_signal(String::new);
    let mut voices: Vec<_> = library.voices.iter().collect();
    voices.sort_by_key(|v| (group_for(v), v.recent, v.label()));
    let current = voices
        .iter()
        .copied()
        .find(|v| v.id == selected())
        .or_else(|| {
            voices
                .iter()
                .copied()
                .filter(|v| v.recent.is_some())
                .min_by_key(|v| v.recent)
        })
        .or_else(|| {
            voices
                .iter()
                .copied()
                .find(|v| v.id == library.default_voice)
        })
        .unwrap_or(voices[0]);
    rsx! {
        crate::controls::Select {
            label: "Голос", value: current.id.clone(),
            options: voices.iter().map(|v| (v.id.clone(), v.label().to_owned())).collect(),
            groups: voices.iter().map(|v| ["Библиотека", "Недавние", "На сервере"][usize::from(group_for(v))].to_owned()).collect(),
            onchange: move |value| selected.set(value)
        }
        for current in [current] {
            VoiceEditor { key: "{library.scope}/{current.id}", state, response, voice: current.clone(), scope: library.scope.clone(),
                active: library.active, is_default: library.default_voice == current.id, revision: library.revision }
        }
    }
}

fn group_for(voice: &Voice) -> u8 {
    if voice.name.is_some() {
        0
    } else if voice.recent.is_some() {
        1
    } else {
        2
    }
}

#[component]
fn VoiceEditor(
    state: ControlState,
    mut response: Resource<Result<Library, String>>,
    voice: Voice,
    scope: String,
    active: bool,
    is_default: bool,
    revision: u64,
) -> Element {
    let mut name = use_signal(|| voice.name.clone().unwrap_or_default());
    let mut audio = use_signal(|| None::<String>);
    let mut pending = use_signal(|| None::<&'static str>);
    let mut feedback = use_signal(|| None::<(bool, String)>);
    let saved = voice.name.is_some();
    let id = voice.id.clone();
    let send = EventHandler::new(move |operation: &'static str| {
        if pending.peek().is_some() {
            return;
        }
        pending.set(Some(operation));
        if operation == "preview" {
            audio.set(None);
        }
        feedback.set(None);
        let id = id.clone();
        let name_value = name.read().trim().to_owned();
        let body =
            json!({"action":operation,"scope":scope,"id":id,"name":name_value,"revision":revision});
        spawn(async move {
            let result = async {
                let result = api::mutate(state, "POST", URL, Some(&body)).await?;
                if operation == "preview" {
                    #[derive(Deserialize)]
                    struct Sample {
                        audio: String,
                    }
                    let sample: Sample = result
                        .json()
                        .await
                        .map_err(|_| "Не удалось загрузить звуковой пример".to_owned())?;
                    audio.set(Some(sample.audio));
                    return Ok(None);
                }
                let new_revision = if operation == "make_default" {
                    #[derive(Deserialize)]
                    struct Saved {
                        revision: u64,
                    }
                    Some(
                        result
                            .json::<Saved>()
                            .await
                            .map_err(|_| "Не удалось прочитать настройки".to_owned())?
                            .revision,
                    )
                } else {
                    None
                };
                if let Some(Ok(library)) = response.write().as_mut() {
                    if let Some(v) = library.voices.iter_mut().find(|v| v.id == id) {
                        match operation {
                            "save" => v.name = Some(name_value),
                            "remove" => {
                                if v.available {
                                    v.name = None;
                                } else {
                                    library.voices.retain(|v| v.id != id);
                                }
                            }
                            "make_default" => {
                                library.default_voice = id;
                                if let Some(revision) = new_revision {
                                    library.revision = revision;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Some(match operation {
                    "save" => "Голос сохранён",
                    "remove" => "Голос убран из библиотеки",
                    _ => "Основной голос изменён",
                }))
            }
            .await;
            match result {
                Ok(Some(message)) => feedback.set(Some((true, message.to_owned()))),
                Ok(None) => {}
                Err(error) => feedback.set(Some((false, error))),
            }
            pending.set(None);
        });
    });
    rsx! {
        if let Some(style) = &voice.style { p { class: "settings-intro", "{style}" } }
        if !voice.available { p { class: "settings-intro", "Голос недоступен на сервере озвучки." } }
        if active && is_default { p { class: "settings-intro", "Основной голос" } }
        if !active { p { class: "settings-intro", "Чтобы выбрать основной голос, включите локальный синтез в настройках сервера." } }
        label { class: "form-field", span { "Название в библиотеке" }
            input { class: "qc-input", maxlength: "80", value: "{name}", disabled: !voice.available || pending().is_some(),
                placeholder: "Например, Диктор", oninput: move |event| name.set(event.value()) }
        }
        div { class: "settings-actions",
            button { class: "qc-button qc-primary", disabled: !voice.available || pending().is_some() || name.read().trim().is_empty() || voice.name.as_deref() == Some(name.read().trim()),
                onclick: move |_| send.call("save"), if saved { "Сохранить название" } else { "Сохранить в библиотеку" } }
            button { class: "qc-button", disabled: !voice.available || pending().is_some(), onclick: move |_| send.call("preview"),
                if pending() == Some("preview") { "Готовим пример…" } else { "Послушать" } }
            if active && !is_default {
                button { class: "qc-button", disabled: !voice.available || pending().is_some(), onclick: move |_| send.call("make_default"), "Сделать основным" }
            }
            if saved { button { class: "qc-button qc-quiet", disabled: pending().is_some(), onclick: move |_| send.call("remove"), "Убрать из библиотеки" } }
        }
        if let Some(src) = audio() { audio { controls: true, autoplay: true, src: "{src}", aria_label: "Пример озвучки" } }
        if let Some((ok, message)) = feedback() { p { class: if ok { "form-feedback success" } else { "form-feedback failure" }, role: "status", "{message}" } }
    }
}
