use dioxus::prelude::*;

use super::{AlarmVolume, ScheduleMusic};
use crate::controls::Select;
use crate::icons::Icon;
use crate::player::{generated_library, music as spotify};
use crate::state::ControlState;

#[component]
pub(super) fn SoundPicker(
    state: ControlState,
    duid: String,
    alarm: bool,
    music: Option<ScheduleMusic>,
    disabled: bool,
    onchange: EventHandler<Option<ScheduleMusic>>,
) -> Element {
    let current = music.as_ref().map(|m| m.source.clone()).unwrap_or_default();
    let standard = if alarm {
        "Стандартный сигнал"
    } else {
        "Только голос"
    };
    rsx! {
        Select {
            label: "Звук", value: current.clone(), disabled,
            options: vec![
                (String::new(), standard.to_owned()),
                ("generated".into(), "Нейромузыка".into()),
                ("spotify".into(), "Spotify".into()),
            ],
            onchange: move |source: String| {
                if source != current {
                    onchange.call((!source.is_empty()).then(|| ScheduleMusic {
                        source, track_id: String::new(), title: String::new(),
                    }));
                }
            }
        }
        for track in music {
            TrackPicker { key: "{track.source}", state, duid: duid.clone(), track, disabled, onchange }
        }
    }
}

#[component]
fn TrackPicker(
    state: ControlState,
    duid: String,
    track: ScheduleMusic,
    disabled: bool,
    onchange: EventHandler<Option<ScheduleMusic>>,
) -> Element {
    let spotify = track.source == "spotify";
    let mut query = use_signal(String::new);
    let mut submitted = use_signal(String::new);
    let mut choices = use_resource(move || {
        let duid = duid.clone();
        let query = submitted();
        async move {
            if !spotify {
                let library = generated_library::load(state, &duid).await?;
                return Ok::<Vec<(String, String)>, String>(
                    library
                        .tracks
                        .into_iter()
                        .map(|t| (t.id, t.title))
                        .collect(),
                );
            }
            if query.is_empty() {
                return Ok(Vec::new());
            }
            let matches = spotify::search(state, &duid, &query).await?;
            Ok(matches
                .tracks
                .into_iter()
                .map(|t| {
                    let title = if t.artists.is_empty() {
                        t.name
                    } else {
                        format!("{} — {}", t.artists, t.name)
                    };
                    (t.uri, title)
                })
                .collect())
        }
    });
    let search = EventHandler::new(move |_| {
        let term = query.peek().trim().to_owned();
        if !term.is_empty() {
            if term == *submitted.peek() {
                choices.restart();
            } else {
                submitted.set(term);
            }
        }
    });
    let loaded = choices.read();
    let result = loaded
        .as_ref()
        .filter(|_| *choices.state().read() == UseResourceState::Ready);
    let mut options = result
        .and_then(|r| r.as_ref().ok())
        .cloned()
        .unwrap_or_default();
    let empty = options.is_empty();
    if !track.track_id.is_empty() && !options.iter().any(|(id, _)| *id == track.track_id) {
        options.insert(0, (track.track_id.clone(), track.title.clone()));
    }
    rsx! {
        if spotify {
            document::Stylesheet { href: asset!("/assets/music.css") }
            div { class: "music-search",
                input { class: "qc-input", r#type: "search", maxlength: "200", disabled,
                    aria_label: "Трек или исполнитель", placeholder: "Трек или исполнитель", value: query,
                    oninput: move |event| query.set(event.value()),
                    onkeydown: move |event| {
                        if event.key() == Key::Enter {
                            event.prevent_default();
                            search.call(());
                        }
                    }
                }
                button { class: "button secondary", r#type: "button", disabled: disabled || query.read().trim().is_empty(),
                    onclick: move |_| search.call(()), Icon { name: "search", size: 16 } "Найти"
                }
            }
        }
        if !options.is_empty() {
            Select {
                label: "Трек", value: track.track_id.clone(), options: options.clone(), disabled,
                onchange: move |id: String| {
                    if let Some((_, title)) = options.iter().find(|(key, _)| *key == id) {
                        onchange.call(Some(ScheduleMusic {
                            source: track.source.clone(), track_id: id, title: title.clone(),
                        }));
                    }
                }
            }
        }
        if !spotify || !submitted.read().is_empty() {
            match result {
                Some(Err(error)) => rsx! {
                    p { class: "form-feedback failure", role: "status", "{error}" }
                    button { class: "text-button", r#type: "button", disabled, onclick: move |_| choices.restart(), "Повторить загрузку" }
                },
                Some(Ok(_)) if empty => rsx! {
                    p { class: "form-feedback", role: "status",
                        if spotify { "Треки не найдены." } else { "Сохраните трек в разделе «Музыка → Своя музыка», и он появится здесь." }
                    }
                },
                None => rsx! { p { class: "form-feedback", role: "status", "Загружаем треки…" } },
                _ => rsx! {},
            }
        }
    }
}

#[component]
pub(super) fn WakeVolume(volume: Option<AlarmVolume>, disabled: bool, onchange: EventHandler<Option<AlarmVolume>>) -> Element {
    rsx! {
        label { class: "toggle-field",
            span { strong { "Громкость пробуждения" } small { "После будильника вернётся прежняя громкость." } }
            input { r#type: "checkbox", checked: volume.is_some(), disabled, onchange: move |e| {
                onchange.call(e.checked().then_some(AlarmVolume { start: 10, target: 40, ramp_seconds: 60 }));
            } }
        }
        if let Some(v) = volume {
            div { class: "form-columns",
                label { class: "form-field", span { "Начальная громкость · {v.start}%" }
                    input { r#type: "range", min: "0", max: "100", value: "{v.start}", disabled, oninput: move |e| {
                        if let Ok(start) = e.value().parse() { onchange.call(Some(AlarmVolume { start, ..v })); }
                    } }
                }
                label { class: "form-field", span { "Целевая громкость · {v.target}%" }
                    input { r#type: "range", min: "0", max: "100", value: "{v.target}", disabled, oninput: move |e| {
                        if let Ok(target) = e.value().parse() { onchange.call(Some(AlarmVolume { target, ..v })); }
                    } }
                }
            }
            if v.start > v.target {
                p { class: "form-feedback failure", role: "status", "Целевая громкость должна быть не ниже начальной." }
            }
            label { class: "form-field", span { "Время нарастания · {v.ramp_seconds} с" }
                input { r#type: "range", min: "0", max: "300", value: "{v.ramp_seconds}", disabled, oninput: move |e| {
                    if let Ok(ramp_seconds) = e.value().parse() { onchange.call(Some(AlarmVolume { ramp_seconds, ..v })); }
                } }
            }
        }
    }
}

#[component]
pub(super) fn PreviewButton(state: ControlState, duid: String, music: Option<ScheduleMusic>, volume: Option<AlarmVolume>, disabled: bool) -> Element {
    let mut pending = use_signal(|| false);
    let mut feedback = use_signal(|| None::<(Option<ScheduleMusic>, Option<AlarmVolume>, Result<(), String>)>);
    let ready = music.as_ref().is_some_and(|m| !m.track_id.is_empty()) && volume.is_none_or(|v| v.start <= v.target);
    let current_result = feedback().and_then(|(tested, levels, result)| (tested == music && levels == volume).then_some(result));
    rsx! {
        div { class: "form-field",
            button { class: "button secondary", r#type: "button", disabled: disabled || pending() || !ready,
                title: "Проиграть выбранный трек на колонке в течение пяти секунд",
                onclick: move |_| {
                    if *pending.peek() || !ready || !state.allowed() { return; }
                    let path = format!("{}/preview", super::endpoint(&duid));
                    let tested = music.clone();
                    let body = serde_json::json!({"music":tested,"volume":volume});
                    pending.set(true);
                    feedback.set(None);
                    spawn(async move {
                        let result = crate::api::mutate(state, "POST", &path, Some(&body)).await.map(|_| ());
                        feedback.set(Some((tested, volume, result)));
                        pending.set(false);
                    });
                },
                if pending() { span { class: "spinner" } "Проверяем…" }
                else { Icon { name: "play", size: 16 } "Проверить будильник" }
            }
            if let Some(result) = current_result {
                match result {
                    Ok(()) => rsx! { small { role: "status", "Проверка завершена." } },
                    Err(error) => rsx! { small { class: "failure", role: "alert", "{error}" } },
                }
            }
        }
    }
}
