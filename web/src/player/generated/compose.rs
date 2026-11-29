use dioxus::prelude::*;
use serde_json::json;

use super::{library::Style, perform, Editor};
use crate::{controls::Select, icons::Icon, state::ControlState};

#[component]
pub(super) fn Composer(
    state: ControlState,
    mut editor: Editor,
    change_style: bool,
    active: bool,
    ready: bool,
    has_library: bool,
    initial: String,
    styles: Vec<Style>,
) -> Element {
    let mut prompt = use_signal(|| initial.clone());
    let mut duration = use_signal(|| "60".to_owned());
    let mut radio = use_signal(|| false);
    let mut style_name = use_signal(String::new);
    let mut manage_styles = use_signal(|| false);
    let mut pending_delete = use_signal(|| None::<String>);
    let seconds = duration().parse::<u32>().ok().filter(|n| (10..=120).contains(n));
    let description = prompt();
    let valid = ready && !description.trim().is_empty()
        && if change_style { description.trim() != initial.trim() } else { seconds.is_some() };
    let chosen = styles.iter().find(|s| s.prompt == description).map(|s| s.name.clone()).unwrap_or_default();
    let mut options = vec![(String::new(), "Своё описание".into())];
    options.extend(styles.iter().map(|s| (s.name.clone(), s.name.clone())));
    let submit_label = match (change_style, radio(), active) {
        (true, _, _) => "Применить к следующим трекам",
        (false, true, true) => "Начать новый эфир",
        (false, true, false) => "Запустить радио",
        (false, false, _) => "Создать трек",
    };
    let submit_icon = if change_style { "check" } else { "play" };
    rsx! {
        section { class: "gm-compose", aria_label: if change_style { "Смена стиля радио" } else { "Создание музыки" },
            div { class: "gm-section-heading",
                h2 { if change_style { "Стиль следующих треков" } else { "Создать музыку" } }
                if active {
                    button { class: "qc-button qc-quiet", r#type: "button", onclick: move |_| editor.form.set(None), "Отмена" }
                }
            }
            form { class: "gm-form", onsubmit: move |e| {
                e.prevent_default();
                if !valid { return; }
                let body = if change_style { json!({"action":"change_style","prompt":prompt().trim()}) }
                    else { json!({"action":if radio() { "radio" } else { "generate" },"prompt":prompt().trim(),"duration":seconds}) };
                perform(state, editor, body);
            },
                if !change_style {
                    div { class: "music-view-switch gm-mode", role: "group", aria_label: "Что создать",
                        button { r#type: "button", aria_pressed: !radio(), onclick: move |_| radio.set(false), "Трек" }
                        button { r#type: "button", aria_pressed: radio(), onclick: move |_| radio.set(true), "Бесконечное радио" }
                    }
                }
                if !styles.is_empty() {
                    Select { label: "Сохранённый стиль".to_owned(), value: chosen, options: options.clone(),
                        onchange: move |value: String| {
                            prompt.set(styles.iter().find(|s| s.name == value).map(|s| s.prompt.clone()).unwrap_or_default());
                        }
                    }
                }
                label { r#for: "generated-music-prompt", "Описание музыки" }
                textarea { class: "qc-input", id: "generated-music-prompt", rows: "2", maxlength: "1000",
                    value: prompt, oninput: move |e| prompt.set(e.value()),
                    placeholder: "По-русски или по-английски, например «спокойный джаз с пианино»",
                }
                if !change_style {
                    label { r#for: "generated-music-duration", if radio() { "Длина каждого трека" } else { "Длина трека" } }
                    div { class: "gm-duration",
                        div { class: "gm-unit",
                            input { class: "qc-input", id: "generated-music-duration", inputmode: "numeric",
                                aria_invalid: seconds.is_none(), aria_describedby: "gm-duration-hint",
                                value: duration, oninput: move |e| duration.set(e.value()) }
                            span { aria_hidden: "true", "сек" }
                        }
                        span { id: "gm-duration-hint", "От 10 до 120 секунд" }
                    }
                    if active { p { class: "gm-next", "Новая музыка заменит текущую на колонке." } }
                }
                div { class: "gm-actions",
                    button { class: "qc-button qc-primary", r#type: "submit", disabled: !valid,
                        Icon { name: submit_icon, size: 16 } "{submit_label}"
                    }
                    if has_library {
                        button { class: "qc-button qc-quiet", r#type: "button", aria_expanded: manage_styles(),
                            onclick: move |_| manage_styles.toggle(), "Мои стили" }
                    }
                }
            }
            if manage_styles() {
                section { class: "gm-styles", aria_label: "Мои стили",
                    form { class: "gm-form", onsubmit: move |e| {
                        e.prevent_default();
                        if !style_name.read().trim().is_empty() && !prompt.read().trim().is_empty() && !(editor.busy)() {
                            perform(state, editor, json!({"action":"save_style","name":style_name().trim(),"prompt":prompt().trim()}));
                        }
                    },
                        label { r#for: "gm-style-name", "Сохранить описание как стиль" }
                        div { class: "gm-inline",
                            input { class: "qc-input", id: "gm-style-name", placeholder: "Название стиля", maxlength: "100", value: style_name, oninput: move |e| style_name.set(e.value()) }
                            button { class: "qc-button", r#type: "submit", disabled: (editor.busy)() || style_name.read().trim().is_empty() || description.trim().is_empty(), "Сохранить стиль" }
                        }
                    }
                    for (name, _) in options.into_iter().skip(1) {
                        {let label = name.clone(); let delete = name.clone(); rsx! {
                            div { key: "{name}", class: "gm-style-row",
                                span { "{name}" }
                                if pending_delete().as_ref() == Some(&name) {
                                    button { class: "qc-button qc-quiet", onclick: move |_| pending_delete.set(None), "Отмена" }
                                    button { class: "qc-button", disabled: (editor.busy)(), onclick: move |_| { perform(state, editor, json!({"action":"delete_style","name":delete})); pending_delete.set(None); }, "Удалить" }
                                } else {
                                    button { class: "qc-button qc-quiet", aria_label: format!("Удалить стиль {label}"),
                                        onclick: move |_| pending_delete.set(Some(label.clone())), Icon { name: "trash", size: 16 } }
                                }
                            }
                        }}
                    }
                }
            }
        }
    }
}
