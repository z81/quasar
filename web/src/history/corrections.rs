use std::collections::BTreeMap;

use dioxus::prelude::*;
use serde_json::json;
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    api,
    state::{ControlState, Entry},
};

/// Suggest the changed words while leaving the final scope of the rule editable.
fn changed_words(original: &str, corrected: &str) -> (String, String) {
    let a: Vec<_> = original.unicode_word_indices().collect();
    let b: Vec<_> = corrected.unicode_word_indices().collect();
    let start = a.iter().zip(&b).take_while(|(a, b)| a.1 == b.1).count();
    let tail = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(a, b)| a.1 == b.1)
        .count();
    let changed = |text: &str, words: &[(usize, &str)]| {
        let diff = &words[start..words.len() - tail];
        diff.first()
            .zip(diff.last())
            .map(|(a, b)| text[a.0..b.0 + b.1.len()].to_owned())
            .unwrap_or_default()
    };
    (changed(original, &a), changed(corrected, &b))
}

#[component]
pub(super) fn Editor(mut state: ControlState, entry: Entry, onclose: EventHandler<()>) -> Element {
    let mut text = use_signal(|| entry.text.clone());
    let expected = use_signal(|| entry.text.clone());
    let mut remember = use_signal(|| false);
    let mut source = use_signal(|| None::<String>);
    let mut target = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(String::new);
    let original = entry.recognized_text.as_ref().unwrap_or(&entry.text);
    let (suggested_source, suggested_target) = changed_words(original, &text.read());
    let heard = source().unwrap_or(suggested_source);
    let replacement = target().unwrap_or(suggested_target);
    let valid = !text.read().trim().is_empty()
        && (text() != expected() || remember())
        && (!remember() || !heard.trim().is_empty() && !replacement.trim().is_empty());

    rsx! {
        form { class:"qc-form pronunciation-editor", onsubmit: move |event| {
            event.prevent_default();
            if *busy.peek() || !valid { return; }
            let body = json!({"expected":expected(),"text":text(),"rule": remember().then(||json!({"heard":heard,"replacement":replacement}))});
            let url = format!("/control/history/{}/correction", api::encoded(&entry.id));
            busy.set(true);
            error.set(String::new());
            spawn(async move {
                let result: Result<Entry,String> = async {
                    api::mutate(state,"PUT",&url,Some(&body)).await?.json().await.map_err(|_|"Не удалось прочитать исправленную реплику.".to_string())
                }.await;
                match result {
                    Ok(saved) => {
                        if let Some(row) = state.history.write().iter_mut().find(|r|r.id==saved.id) { *row = saved; }
                        state.notice.set(Some(if remember() { "Реплика и замена для колонки сохранены." } else { "Реплика исправлена." }.into()));
                        onclose.call(());
                    }
                    Err(e) => { error.set(e); busy.set(false); }
                }
            });
        },
            label { class:"form-field", span { "Что вы сказали" }
                textarea { class:"qc-input", rows:"2", maxlength:"4000", value:text, disabled:busy(), oninput:move |e| { text.set(e.value()); error.set(String::new()); } }
            }
            label { class:"toggle-field", span { "Запомнить замену для этой колонки" }
                input { r#type:"checkbox", checked:remember(), disabled:busy(), onchange:move |e| { remember.set(e.checked()); error.set(String::new()); } }
            }
            if remember() {
                label { class:"form-field", span { "Слова в расшифровке" }
                    input { class:"qc-input", maxlength:"100", value:heard.clone(), disabled:busy(), oninput:move |e| { source.set(Some(e.value())); error.set(String::new()); } }
                }
                label { class:"form-field", span { "Заменять на" }
                    input { class:"qc-input", maxlength:"120", value:replacement.clone(), disabled:busy(), oninput:move |e| { target.set(Some(e.value())); error.set(String::new()); } }
                }
            }
            if !error().is_empty() { p { class:"form-feedback failure", role:"alert", "{error}" } }
            div { class:"settings-actions",
                button { class:"qc-button qc-primary", r#type:"submit", disabled:busy() || !valid, "Сохранить исправление" }
                button { class:"qc-button qc-quiet", r#type:"button", disabled:busy(), onclick:move |_|onclose.call(()), "Отмена" }
            }
        }
    }
}

#[component]
pub(super) fn Rules(state: ControlState, onback: EventHandler<()>) -> Element {
    let devices: Vec<_> = state
        .devices
        .read()
        .iter()
        .filter(|d| d.duid != "all")
        .map(|d| (d.duid.clone(), d.label().to_string()))
        .collect();
    let mut selected = use_signal(|| state.selected.peek().clone());
    let id = devices
        .iter()
        .find(|(id, _)| id == &selected())
        .or_else(|| devices.first())
        .map(|d| d.0.clone());
    rsx! {
        section { class:"card settings-card qc-form",
            div { class:"history-heading",
                h2 { "Замены распознавания" }
                button { class:"text-button", r#type:"button", onclick:move |_|onback.call(()), "К истории" }
            }
            if let Some(id) = id {
                crate::controls::Select { label:"Колонка", value:id.clone(), options:devices, onchange:move |duid|selected.set(duid) }
                for duid in [id] { RuleList { key:"{duid}", state, duid } }
            } else {
                p { "Здесь появятся колонки с голосовым управлением." }
            }
        }
    }
}

#[component]
fn RuleList(state: ControlState, duid: String) -> Element {
    type Entries = BTreeMap<String, String>;
    let url = format!("/devices/{}/recognition-rules", api::encoded(&duid));
    let mut rules = use_resource({
        let url = url.clone();
        move || {
            let url = url.clone();
            async move { api::get::<Entries>(state, &url).await }
        }
    });
    let mut busy = use_signal(|| false);
    let mut error = use_signal(String::new);
    rsx! {
        match rules() {
            Some(Ok(list)) if list.is_empty() => rsx! { p { class:"field-help", "Чтобы добавить замену, откройте голосовую реплику в истории и нажмите «Я сказал…»." } },
            Some(Ok(list)) => rsx! { div { class:"entry-actions",
                for (heard, replacement) in list {
                    div { class:"action-result", key:"{heard}",
                        span { "{heard} → {replacement}" }
                        button { class:"text-button", r#type:"button", aria_label:"Удалить замену {heard}", disabled:busy(), onclick:{
                            let url=url.clone(); move |_| {
                                if *busy.peek() { return; }
                                busy.set(true); error.set(String::new());
                                let url=url.clone(); let body=json!({"heard":heard});
                                spawn(async move {
                                    let result: Result<Entries,String> = async {
                                        api::mutate(state,"DELETE",&url,Some(&body)).await?.json().await.map_err(|_|"Не удалось прочитать замены.".to_string())
                                    }.await;
                                    match result { Ok(list)=>rules.set(Some(Ok(list))),Err(reason)=>error.set(reason) }
                                    busy.set(false);
                                });
                            }
                        }, "Удалить" }
                    }
                }
            } },
            Some(Err(reason)) => rsx! { p { class:"form-feedback failure", role:"alert", "{reason}" } },
            None => rsx! { p { role:"status", "Загрузка замен…" } },
        }
        if !error().is_empty() { p { class:"form-feedback failure", role:"alert", "{error}" } }
    }
}
