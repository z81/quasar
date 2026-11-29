use std::collections::BTreeMap;

use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::json;
use unicode_segmentation::UnicodeSegmentation;

use crate::{api, state::ControlState};

const URL: &str = "/settings/pronunciations";

#[derive(Clone, Deserialize, PartialEq)]
struct Dictionary {
    entries: BTreeMap<String, String>,
    preview: bool,
}

#[component]
pub fn Answer(state: ControlState, text: String) -> Element {
    let mut editing = use_signal(|| false);
    rsx! {
        div { class: "alice-answer",
            span { class: "answer-label", crate::icons::Icon { name: "spark", size: 13 } "АЛИСА" }
            if editing() {
                Words { state, text }
            } else {
                p { "{text}" }
            }
            button { class: "text-button", r#type: "button", aria_expanded: editing(), onclick: move |_| editing.toggle(),
                if editing() { "Закрыть редактор" } else { "Исправить произношение" }
            }
        }
    }
}

#[component]
fn Words(state: ControlState, text: String) -> Element {
    let mut dictionary = use_resource(move || api::get::<Dictionary>(state, URL));
    let mut selection = use_signal(|| None::<(String, String)>);
    let mut message = use_signal(String::new);
    let sentences: Vec<_> = text
        .split_sentence_bounds()
        .map(std::rc::Rc::<str>::from)
        .collect();
    rsx! {
        small { "Выберите слово в ответе" }
        p { class: "pronunciation-words",
            for sentence in &sentences {
                for (offset, part) in sentence.split_word_bound_indices() {
                    if part.unicode_words().next().is_some() {
                        {
                            let word = part.to_owned();
                            let text = sentence.clone();
                            rsx! { button { r#type: "button", class: "pronunciation-word",
                                aria_pressed: selection.read().as_ref().is_some_and(|(w, _)| w.to_lowercase() == word.to_lowercase()),
                                onclick: move |_| {
                                    message.set(String::new());
                                    let start = text[..offset].char_indices().rev().nth(100).map(|(i,_)|i).unwrap_or(0);
                                    let sample = text[start..].trim().chars().take(400).collect::<String>();
                                    selection.set(Some((word.clone(),sample)));
                                }, "{part}" } }
                        }
                    } else { "{part}" }
                }
            }
        }
        match dictionary().as_ref() {
            Some(Err(error)) => rsx! { p { class:"form-feedback failure", role:"alert", "{error}" } },
            Some(Ok(list)) => rsx! {
                for (word, sample) in selection().into_iter() {
                    Editor { key: "{word}/{sample}", state, word, sample, dictionary: list.clone(),
                        oncommit: move |(list, notice, _)| { dictionary.set(Some(Ok(list))); selection.set(None); message.set(notice); }
                    }
                }
            },
            None => rsx! { small { role: "status", "Загрузка словаря…" } },
        }
        if !message().is_empty() { p { class:"form-feedback", role:"status", "{message}" } }
    }
}

#[component]
pub fn Settings(state: ControlState) -> Element {
    let mut dictionary = use_resource(move || api::get::<Dictionary>(state, URL));
    let mut selected = use_signal(String::new);
    let mut message = use_signal(String::new);
    rsx! {
        section { class:"card settings-card qc-form",
            h2 { "Словарь произношений" }
            match dictionary().as_ref() {
                None => rsx! { p { role:"status", "Загрузка словаря…" } },
                Some(Err(error)) => rsx! { p { class:"form-feedback failure", role:"alert", "{error}" } },
                Some(Ok(list)) => rsx! {
                    if !list.entries.is_empty() {
                        crate::controls::Select { label:"Запись", value: selected(),
                            options: std::iter::once((String::new(),"Добавить слово".to_owned()))
                                .chain(list.entries.iter().map(|(word, reading)| (word.clone(),format!("{word} — {reading}")))).collect(),
                            onchange: move |word| { selected.set(word); message.set(String::new()); }
                        }
                    }
                    for word in [selected()] {
                        Editor { key: "{word}", state, word: word.clone(), sample: word, dictionary: list.clone(),
                            oncommit: move |(list, notice, word): (Dictionary, String, Option<String>)| {
                                selected.set(word.unwrap_or_default());
                                dictionary.set(Some(Ok(list))); message.set(notice);
                            }
                        }
                    }
                },
            }
            if !message().is_empty() { p { class:"form-feedback", role:"status", "{message}" } }
        }
    }
}

#[component]
fn Editor(
    state: ControlState,
    word: String,
    sample: String,
    dictionary: Dictionary,
    oncommit: EventHandler<(Dictionary, String, Option<String>)>,
) -> Element {
    let mut spelling = use_signal(|| word.clone());
    let mut reading = use_signal(|| {
        dictionary
            .entries
            .get(&word.to_lowercase())
            .cloned()
            .unwrap_or_default()
    });
    let mut phrase = use_signal(|| sample);
    let mut audio = use_signal(String::new);
    let mut error = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let valid = !spelling.read().trim().is_empty() && !reading.read().trim().is_empty();
    let preview = dictionary.preview;
    let send = use_callback(move |action: &'static str| {
        if *busy.peek() {
            return;
        }
        let word = spelling.peek().trim().to_owned();
        let value = reading.peek().trim().to_owned();
        let text = phrase.peek().trim().to_owned();
        let body = match action {
            "remove" => json!({"action":action,"word":word}),
            "preview" => {
                json!({"action":action,"word":word,"reading":value,"text":if text.is_empty(){&word}else{&text}})
            }
            _ => json!({"action":action,"word":word,"reading":value}),
        };
        busy.set(true);
        error.set(String::new());
        audio.set(String::new());
        spawn(async move {
            let result: Result<(), String> = async {
                let response = api::mutate(state, "POST", URL, Some(&body)).await?;
                if action == "preview" {
                    #[derive(Deserialize)]
                    struct Clip {
                        audio: String,
                    }
                    let clip = response
                        .json::<Clip>()
                        .await
                        .map_err(|_| "Не удалось прочитать звуковой пример")?;
                    audio.set(clip.audio);
                } else {
                    let list = response
                        .json::<Dictionary>()
                        .await
                        .map_err(|_| "Не удалось прочитать словарь")?;
                    let removed = action == "remove";
                    let notice = if removed {
                        format!("Слово «{word}» удалено")
                    } else {
                        format!("Произношение «{word}» сохранено")
                    };
                    oncommit.call((list, notice, (!removed).then(|| word.to_lowercase())));
                }
                Ok(())
            }
            .await;
            if let Err(reason) = result {
                error.set(reason);
            }
            busy.set(false);
        });
    });
    rsx! {
        div { class:"qc-form pronunciation-editor",
            label { class:"form-field", span { "Слово" }
                input { class:"qc-input", maxlength:"80", value:spelling, disabled: busy() || !word.is_empty(),
                    oninput: move |e| {spelling.set(e.value());audio.set(String::new());} }
            }
            label { class:"form-field", span { "Как произносить" }
                input { class:"qc-input", maxlength:"160", value:reading, disabled:busy(), placeholder:"Например, Квэн",
                    oninput: move |e| {reading.set(e.value());audio.set(String::new());} }
            }
            if preview {
                label { class:"form-field", span { "Фраза для прослушивания" }
                    textarea { maxlength:"400", value:phrase, disabled:busy(), placeholder:"По умолчанию прозвучит выбранное слово",
                        oninput: move |e| {phrase.set(e.value());audio.set(String::new());} }
                }
            }
            div { class:"settings-actions",
                button { class:"qc-button qc-primary", r#type:"button", disabled:busy() || !valid, onclick:move |_| send.call("save"), "Сохранить" }
                if preview {
                    button { class:"qc-button", r#type:"button", disabled:busy() || !valid, onclick:move |_| send.call("preview"), "Прослушать фразу" }
                }
                if dictionary.entries.contains_key(&spelling().trim().to_lowercase()) {
                    button { class:"qc-button qc-quiet", r#type:"button", disabled:busy(), onclick:move |_| send.call("remove"), "Удалить слово" }
                }
            }
            if !audio().is_empty() { audio { controls:true, autoplay:true, src:audio() } }
            if !error().is_empty() { p { class:"form-feedback failure", role:"alert", "{error}" } }
        }
    }
}
