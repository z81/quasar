use std::collections::HashMap;

use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{api, icons::Icon, state::ControlState};

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Track {
    pub(crate) uri: String,
    pub name: String,
    pub artists: String,
    pub album: String,
    duration_ms: Option<u64>,
    url: Option<String>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(super) struct ExternalPlayback {
    pub track: Track,
    pub device_name: String,
    pub cover_url: Option<String>,
    position_ms: Option<u64>,
    can_transfer: bool,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Authorization {
    configured: bool,
    connected: bool,
    reconnect_required: bool,
    missing_scopes: Vec<String>,
    redirect_uri: Option<String>,
    automatic_callback: bool,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
struct MusicStatus {
    external: Option<ExternalPlayback>,
    track: Option<Track>,
    position_ms: Option<u64>,
    duration_ms: Option<u64>,
    playing: bool,
    shuffle: Option<bool>,
    repeat: Option<String>,
    capabilities: HashMap<String, bool>,
    authorization: Authorization,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct LyricLine {
    at_ms: u64,
    text: String,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct Content {
    pub(crate) tracks: Vec<Track>,
    lines: Vec<LyricLine>,
    plain: Option<String>,
    message: Option<String>,
    name: Option<String>,
    genres: Vec<String>,
    followers: Option<u64>,
    url: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
struct Editor {
    status: Signal<Option<MusicStatus>>,
    received_at: Signal<f64>,
    busy: Signal<bool>,
    error: Signal<Option<String>>,
    notice: Signal<Option<String>>,
    tab: Signal<String>,
    query: Signal<String>,
    content: Signal<Option<Content>>,
    content_error: Signal<Option<String>>,
    content_loading: Signal<bool>,
    generation: Signal<u64>,
    saved: Signal<Option<bool>>,
}

fn endpoint(duid: &str) -> String {
    format!("/devices/{}/player/music", api::encoded(duid))
}

pub(crate) async fn search(state: ControlState, duid: &str, query: &str) -> Result<Content, String> {
    api::get(state, &format!("{}?op=search&q={}", endpoint(duid), api::encoded(query))).await
}

async fn refresh(state: ControlState, duid: &str, mut editor: Editor) {
    match api::get::<MusicStatus>(state, &endpoint(duid)).await {
        Ok(status) => {
            editor.received_at.set(js_sys::Date::now());
            editor.status.set(Some(status));
            editor.error.set(None);
        }
        Err(error) => {
            editor.status.set(None);
            editor.error.set(Some(error));
        }
    }
}

fn section(state: ControlState, duid: String, mut editor: Editor, tab: String) {
    let generation = *editor.generation.peek() + 1;
    editor.generation.set(generation);
    editor.content.set(None);
    editor.content_error.set(None);
    editor
        .content_loading
        .set(!tab.is_empty() && tab != "search");
    if tab.is_empty() || tab == "search" {
        return;
    }
    spawn(async move {
        let result = api::get::<Content>(state, &format!("{}?op={}", endpoint(&duid), tab)).await;
        if *editor.generation.peek() != generation {
            return;
        }
        editor.content_loading.set(false);
        match result {
            Ok(content) => editor.content.set(Some(content)),
            Err(error) => editor.content_error.set(Some(error)),
        }
    });
}

fn perform(state: ControlState, duid: String, mut editor: Editor, body: Value) {
    if *editor.busy.peek() {
        return;
    }
    editor.busy.set(true);
    editor.error.set(None);
    editor.notice.set(None);
    spawn(async move {
        match api::mutate(state, "POST", &endpoint(&duid), Some(&body)).await {
            Ok(_) => {
                editor.notice.set(Some("Spotify принял запрос".into()));
                if body["action"] == "save" {
                    editor.saved.set(body["saved"].as_bool());
                }
                refresh(state, &duid, editor).await;
                let tab = editor.tab.peek().clone();
                section(state, duid, editor, tab);
                api::refresh_player(state).await;
            }
            Err(error) => editor.error.set(Some(error)),
        }
        editor.busy.set(false);
    });
}

fn authorize(
    state: ControlState,
    duid: String,
    mut editor: Editor,
    mut manual_link: Signal<Option<String>>,
) {
    if *editor.busy.peek() {
        return;
    }
    editor.busy.set(true);
    editor.error.set(None);
    manual_link.set(None);
    spawn(async move {
        let result = async {
            let response = api::mutate(
                state,
                "POST",
                &endpoint(&duid),
                Some(&json!({"action":"authorize_start"})),
            )
            .await?;
            let value = response
                .json::<Value>()
                .await
                .map_err(|_| "Не удалось подготовить вход в Spotify".to_owned())?;
            let url = value["authorize_url"]
                .as_str()
                .filter(|url| url.starts_with("https://accounts.spotify.com/authorize?"))
                .ok_or("Сервер не вернул ссылку Spotify")?
                .to_owned();
            if value["automatic_callback"] == true {
                web_sys::window()
                    .ok_or("Браузер недоступен")?
                    .location()
                    .set_href(&url)
                    .map_err(|_| "Не удалось открыть Spotify".to_owned())?;
            } else {
                manual_link.set(Some(url));
            }
            Ok::<(), String>(())
        }
        .await;
        if let Err(error) = result {
            editor.error.set(Some(error));
        }
        editor.busy.set(false);
    });
}

fn time_label(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[component]
pub(super) fn MusicPanel(
    state: ControlState,
    expanded: bool,
    external: Signal<Option<ExternalPlayback>>,
) -> Element {
    let duid = (state.selected)();
    rsx! {
        if !duid.is_empty() { MusicForStation { key: "{duid}", state, duid, expanded, external } }
    }
}

#[component]
fn MusicForStation(
    state: ControlState,
    duid: String,
    expanded: bool,
    mut external: Signal<Option<ExternalPlayback>>,
) -> Element {
    let editor = Editor {
        status: use_signal(|| None::<MusicStatus>),
        received_at: use_signal(js_sys::Date::now),
        busy: use_signal(|| false),
        error: use_signal(|| None::<String>),
        notice: use_signal(|| None::<String>),
        tab: use_signal(move || {
            if expanded {
                "queue".into()
            } else {
                String::new()
            }
        }),
        query: use_signal(String::new),
        content: use_signal(|| None::<Content>),
        content_error: use_signal(|| None::<String>),
        content_loading: use_signal(|| false),
        generation: use_signal(|| 0),
        saved: use_signal(|| None::<bool>),
    };
    let mut clock = use_signal(js_sys::Date::now);
    let mut seek = use_signal(|| None::<u64>);
    let mut redirect = use_signal(String::new);
    let manual_link = use_signal(|| None::<String>);
    let poll_duid = duid.clone();
    use_future(move || {
        let duid = poll_duid.clone();
        async move {
            if duid.is_empty() {
                return;
            }
            loop {
                refresh(state, &duid, editor).await;
                gloo_timers::future::TimeoutFuture::new(10000).await;
            }
        }
    });
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(500).await;
            clock.set(js_sys::Date::now());
        }
    });
    let track_uri = use_memo(move || {
        editor
            .status
            .read()
            .as_ref()
            .and_then(|value| value.external.as_ref().map(|e| &e.track).or(value.track.as_ref()))
            .map(|track| track.uri.clone())
            .unwrap_or_default()
    });
    let section_duid = duid.clone();
    use_effect(move || {
        let _uri = track_uri();
        let tab = (editor.tab)();
        section(state, section_duid.clone(), editor, tab);
    });
    let saved_duid = duid.clone();
    let library_ready = use_memo(move || {
        editor.status.read().as_ref().is_some_and(|status| {
            status.authorization.connected
                && !status
                    .authorization
                    .missing_scopes
                    .iter()
                    .any(|scope| scope == "user-library-read")
        })
    });
    use_effect(move || {
        let uri = track_uri();
        let ready = library_ready();
        let mut editor = editor;
        seek.set(None);
        editor.saved.set(None);
        if uri.is_empty() || !ready {
            return;
        }
        let duid = saved_duid.clone();
        spawn(async move {
            let result = api::get::<Value>(
                state,
                &format!("{}?op=saved&uri={}", endpoint(&duid), api::encoded(&uri)),
            )
            .await;
            if *track_uri.peek() != uri {
                return;
            }
            if let Ok(value) = result {
                editor.saved.set(value["saved"].as_bool());
            }
        });
    });
    use_effect(move || {
        let generated = (state.player)().as_ref().is_some_and(|p| p.source.as_deref() == Some("Stable Audio"));
        let latest = editor
            .status
            .read()
            .as_ref()
            .and_then(|s| if generated { None } else { s.external.clone() });
        if *external.peek() != latest {
            external.set(latest);
        }
    });
    let mut snapshot = (editor.status)().unwrap_or_default();
    let generated = (state.player)().as_ref().is_some_and(|p| p.source.as_deref() == Some("Stable Audio"));
    if generated {
        snapshot.external = None;
        snapshot.position_ms = None;
        snapshot.duration_ms = None;
        snapshot.playing = false;
        snapshot.capabilities.clear();
    }
    if let Some(other) = &snapshot.external {
        snapshot.track = Some(other.track.clone());
        snapshot.position_ms = other.position_ms;
        snapshot.duration_ms = other.track.duration_ms;
        snapshot.playing = true;
    }
    let transfer_duid = duid.clone();
    let transfer_uri = snapshot
        .external
        .as_ref()
        .map(|e| e.track.uri.clone())
        .unwrap_or_default();
    let uri = track_uri();
    let can_send = state.can_send() && !(editor.busy)();
    let can = |name: &str| can_send && snapshot.capabilities.get(name).copied().unwrap_or(false);
    let elapsed = if snapshot.playing {
        (clock() - (editor.received_at)()).clamp(0.0, 15000.0) as u64
    } else {
        0
    };
    let position = snapshot
        .position_ms
        .map(|value| (value + elapsed).min(snapshot.duration_ms.unwrap_or(u64::MAX)));
    let duration = snapshot.duration_ms.unwrap_or(0);
    let can_seek = can("seek") && duration > 0;
    let can_shuffle = can("shuffle");
    let can_repeat = can("repeat");
    let can_queue = can("queue");
    let can_save = !generated && snapshot.authorization.connected
        && snapshot
            .authorization
            .missing_scopes
            .iter()
            .all(|scope| scope != "user-library-modify")
        && !(editor.busy)();
    let shuffle = snapshot.shuffle.unwrap_or(false);
    let repeat = snapshot.repeat.as_deref().unwrap_or("off");
    let next_repeat = match repeat {
        "off" => "context",
        "context" => "track",
        _ => "off",
    };
    let repeat_label = match repeat {
        "context" => "Повтор очереди",
        "track" => "Повтор трека",
        _ => "Без повтора",
    };
    let player = (state.player)();
    let transport_enabled = state.can_send() && snapshot.external.is_none();
    let can_pause = player.as_ref().is_some_and(|p| p.capabilities.pause);
    let playing = player.as_ref().is_some_and(|p| matches!(p.state.as_str(), "playing" | "buffering"));
    let source = player
        .as_ref()
        .and_then(|p| p.source.clone())
        .unwrap_or_else(|| "Музыка".into());
    let saved = (editor.saved)();
    let tab = (editor.tab)();
    let content = (editor.content)();
    let content_loading = (editor.content_loading)();
    let section_title = match tab.as_str() {
        "queue" => "Далее в очереди",
        "search" => "Поиск музыки",
        "lyrics" => "Текст песни",
        "artist" => "Об исполнителе",
        "related" => "Похожие треки",
        _ => "Музыка",
    };
    let seek_progress = if duration > 0 {
        (seek().or(position).unwrap_or(0) as f64 / duration as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let current_line = content.as_ref().and_then(|value| {
        value
            .lines
            .iter()
            .rposition(|line| position.is_some_and(|position| position >= line.at_ms))
    });
    let seek_duid = duid.clone();
    let seek_uri = uri.clone();
    let shuffle_duid = duid.clone();
    let repeat_duid = duid.clone();
    let save_duid = duid.clone();
    let save_uri = uri.clone();
    let search_duid = duid.clone();
    let popup_duid = duid.clone();
    let auth_duid = duid.clone();
    let start_auth_duid = duid.clone();
    rsx! {
        document::Stylesheet { href: asset!("/assets/music.css") }
        div { class: "music-panel",
            div { class: "music-playback-bar",
                if let Some(position) = position {
                    div { class: "music-progress",
                        span { "{time_label(seek().unwrap_or(position))}" }
                        input { r#type: "range", min: "0", max: "{duration}", step: "1000", value: "{seek().unwrap_or(position)}", disabled: !can_seek,
                            aria_label: "Позиция в треке", style: "--range-progress: {seek_progress}%",
                            oninput: move |event| seek.set(event.value().parse::<u64>().ok()),
                            onchange: move |_| {
                                let selected_position = *seek.peek();
                                if let Some(position) = selected_position {
                                    perform(state, seek_duid.clone(), editor, json!({"action":"seek","position_ms":position,"expected_uri":seek_uri}));
                                    seek.set(None);
                                }
                            }
                        }
                        span { "{time_label(duration)}" }
                    }
                }
                if let Some(other) = &snapshot.external {
                    div { class: "music-actions music-transfer",
                        button { class: "button primary", disabled: !can_send || !other.can_transfer,
                            onclick: move |_| perform(state, transfer_duid.clone(), editor, json!({"action":"transfer","expected_uri":transfer_uri})),
                            if (editor.busy)() { "Переносим…" } else { "Играть на колонке" }
                        }
                        if !other.can_transfer { span { class: "sr-only", "Колонка недоступна в Spotify Connect" } }
                    }
                } else {
                div { class: "music-actions", role: "group", aria_label: "Управление воспроизведением",
                    button { class: "music-mode", disabled: !can_shuffle, aria_pressed: shuffle, aria_label: "Перемешать", title: "Перемешать", onclick: move |_| perform(state, shuffle_duid.clone(), editor, json!({"action":"shuffle","enabled":!shuffle})), Icon { name: "shuffle", size: 20 } }
                    for (action, icon, label, available) in [
                        ("previous", "previous", "Предыдущий трек", player.as_ref().is_some_and(|p| p.capabilities.previous)),
                        if playing { ("pause", "pause", "Пауза", can_pause) } else { ("resume", "play", "Продолжить", player.as_ref().is_some_and(|p| p.capabilities.resume)) },
                        ("next", "next", "Следующий трек", player.as_ref().is_some_and(|p| p.capabilities.next)),
                    ] {
                        button { class: if matches!(action, "pause" | "resume") { "player-button player-toggle" } else { "player-button" }, disabled: !transport_enabled || !available,
                            aria_label: label, title: label, onclick: move |_| api::player_action(state, action, None), Icon { name: icon, size: 23 }
                        }
                    }
                    button { class: "music-mode music-repeat", disabled: !can_repeat, aria_pressed: repeat != "off", aria_label: "{repeat_label}", title: "{repeat_label}",
                        onclick: move |_| perform(state, repeat_duid.clone(), editor, json!({"action":"repeat","mode":next_repeat})),
                        Icon { name: "repeat", size: 20 }
                        if repeat == "track" { span { class: "repeat-one", "1" } }
                    }
                }
                }
                button { class: "music-source", r#type: "button", aria_label: "Открыть меню музыки", title: "Очередь, поиск и другие функции", aria_haspopup: if expanded { None } else { Some("dialog") },
                    "popovertarget": if expanded { None } else { Some("music-tools") }, "popovertargetaction": if expanded { None } else { Some("show") },
                    onclick: move |_| {
                        let mut editor = editor;
                        let tab = editor.tab.peek().clone();
                        if tab.is_empty() { editor.tab.set("queue".into()); }
                        else if tab != "search" { section(state, popup_duid.clone(), editor, tab); }
                        if expanded { document::eval("document.getElementById('music-tools')?.scrollIntoView({behavior:'smooth',block:'start'});"); }
                    },
                    if source == "Spotify" {
                        svg { class: "music-source-mark", width: "23", height: "23", view_box: "0 0 24 24", "aria-hidden": "true",
                            circle { cx: "12", cy: "12", r: "11", fill: "#56dd8e" }
                            path { d: "M5.5 8.7c4.6-1.6 9-1.2 13 1 M6.3 12c3.9-1.3 7.7-1 11 1 M7 15.3c3.1-.9 6.2-.7 9 .7", fill: "none", stroke: "#06354e", stroke_width: "1.8", stroke_linecap: "round" }
                        }
                    }
                    else { Icon { name: "music", size: 17 } }
                    span { "{source}" } Icon { name: "chevron", size: 14 }
                }
            }
            if let Some(error) = (editor.error)() { p { class: "form-feedback failure", role: "alert", "{error}" } }
            if let Some(notice) = (editor.notice)() { p { class: "player-note", role: "status", "{notice}" } }
            div { id: "music-tools", class: if expanded { "music-popup music-library" } else { "music-popup" }, "popover": if expanded { None } else { Some("auto") }, role: if expanded { "region" } else { "dialog" }, aria_labelledby: "music-tools-title",
                div { class: "music-popup-heading",
                    h2 { id: "music-tools-title", "Музыка" }
                    div { class: "music-popup-actions",
                        if !uri.is_empty() {
                            button { class: "music-icon-button music-save", disabled: !can_save || saved.is_none(), aria_pressed: saved.unwrap_or(false), aria_label: if saved == Some(true) { "Убрать из любимых" } else { "В любимые" }, title: if saved == Some(true) { "Убрать из любимых" } else { "В любимые" }, onclick: move |_| perform(state, save_duid.clone(), editor, json!({"action":"save","uri":save_uri,"saved":!saved.unwrap_or(false)})), Icon { name: "heart", size: 19 } }
                        }
                        button { class: "music-icon-button", disabled: !transport_enabled, aria_label: "Остановить воспроизведение", title: "Остановить", onclick: move |_| api::player_action(state,"stop",None), Icon { name: "stop", size: 17 } }
                        if !expanded { button { class: "music-icon-button", r#type: "button", aria_label: "Закрыть меню музыки", title: "Закрыть", "popovertarget": "music-tools", "popovertargetaction": "hide", Icon { name: "close", size: 20 } } }
                    }
                }
            div { class: "music-tabs", role: "group", aria_label: "Музыка",
                for (name, label, icon) in [("queue", "Очередь", "list"), ("search", "Поиск", "search"), ("lyrics", "Текст песни", "file"), ("artist", "Исполнитель", "user"), ("related", "Похожие", "spark")] {
                    button { class: if tab == name { "music-tab active" } else { "music-tab" }, aria_pressed: "{tab == name}", autofocus: !expanded && name == "queue", onclick: move |_| { let mut editor = editor; editor.tab.set(name.into()); }, Icon { name: icon, size: 16 } "{label}" }
                }
            }
            if !tab.is_empty() {
                div { class: "music-content", aria_busy: "{content_loading}",
                    div { class: "music-content-heading",
                        h3 { "{section_title}" }
                        if let Some(count) = content.as_ref().filter(|_| matches!(tab.as_str(), "queue" | "search" | "related")).map(|value| value.tracks.len()) {
                            span { class: "music-result-count", "{count}" }
                        }
                    }
                    if tab == "search" {
                        form { class: "music-search", onsubmit: move |event| {
                            event.prevent_default();
                            let mut editor = editor;
                            let query = editor.query.peek().trim().to_owned();
                            if query.is_empty() { return; }
                            let duid = search_duid.clone();
                            let generation = *editor.generation.peek() + 1;
                            editor.generation.set(generation); editor.content.set(None); editor.content_error.set(None); editor.content_loading.set(true);
                            spawn(async move {
                                let result = search(state, &duid, &query).await;
                                if *editor.generation.peek() != generation { return; }
                                editor.content_loading.set(false);
                                match result { Ok(value) => editor.content.set(Some(value)), Err(error) => editor.content_error.set(Some(error)) }
                            });
                        },
                            input { r#type: "search", maxlength: "200", aria_label: "Название трека или исполнитель", placeholder: "Трек или исполнитель", value: "{editor.query}", oninput: move |event| { let mut editor = editor; editor.query.set(event.value()); } }
                            button { class: "button secondary", r#type: "submit", disabled: !snapshot.authorization.connected || content_loading, Icon { name: "search", size: 16 } "Найти" }
                        }
                    }
                    if let Some(error) = (editor.content_error)() { p { class: "form-feedback failure", role: "status", "{error}" } }
                    else if let Some(content) = content {
                        if let Some(message) = content.message { p { class: "music-content-hint", "{message}" } }
                        if matches!(tab.as_str(), "queue" | "search" | "related") {
                            if content.tracks.is_empty() { p { class: "music-empty", if tab == "search" { "Ничего не найдено. Попробуйте другое название." } else { "Пока здесь нет треков" } } }
                            ol { class: "music-track-list",
                                for (index, track) in content.tracks.into_iter().enumerate() {
                                    MusicTrack { key: "{index}:{track.uri}", state, duid: duid.clone(), editor, index, track, can_play: can_send && snapshot.authorization.connected, can_queue }
                                }
                            }
                        }
                        if tab == "lyrics" {
                            p { class: "player-note", a { href: "https://lrclib.net", target: "_blank", rel: "noopener noreferrer", "Текст: LRCLIB" } }
                            if !content.lines.is_empty() {
                                if let Some(index) = current_line { p { class: "music-current-lyric", "{content.lines[index].text}" } }
                                div { class: "music-lyrics",
                                    for (index, line) in content.lines.into_iter().enumerate() { p { class: if current_line == Some(index) { "current" } else { "" }, "{line.text}" } }
                                }
                            } else if let Some(plain) = content.plain { p { class: "music-lyrics plain", "{plain}" } }
                            else { p { class: "music-empty", "Текст этой песни пока не найден" } }
                        }
                        if tab == "artist" {
                            if let Some(name) = content.name { h3 { "{name}" } }
                            if !content.genres.is_empty() { p { {content.genres.join(", ")} } }
                            if let Some(count) = content.followers { p { "Подписчики: {count}" } }
                            if let Some(url) = content.url { a { href: url, target: "_blank", rel: "noopener noreferrer", "Исполнитель в Spotify" } }
                        }
                    } else if content_loading { p { class: "music-empty", role: "status", "Загружаем музыку…" } }
                    else if tab == "search" { p { class: "music-empty", "Найдите трек по названию или исполнителю" } }
                }
            }
            if snapshot.authorization.configured && (!snapshot.authorization.connected || snapshot.authorization.reconnect_required) {
                details { class: "music-auth",
                    summary { if snapshot.authorization.connected { "Разрешить доступ к любимым трекам" } else { "Подключить управление Spotify" } }
                    if snapshot.authorization.automatic_callback {
                        p { "Войдите в Spotify и разрешите доступ. После входа браузер автоматически вернётся в пульт." }
                    } else {
                        p { "Серверный HTTPS callback не настроен. Для ручного входа откройте ссылку, разрешите доступ и вставьте полный адрес перенаправления ниже." }
                    }
                    button { class: "button secondary", disabled: (editor.busy)(), onclick: move |_| authorize(state, start_auth_duid.clone(), editor, manual_link), "Войти в Spotify" }
                    if let Some(uri) = snapshot.authorization.redirect_uri.as_ref() {
                        p { "В приложении Spotify должен быть разрешён Redirect URI: " code { "{uri}" } }
                    }
                    if !snapshot.authorization.automatic_callback {
                        if let Some(url) = manual_link() { p { a { href: url, target: "_blank", rel: "noopener noreferrer", "Открыть Spotify для входа ↗" } } }
                        form { class: "music-search", onsubmit: move |event| { event.prevent_default(); perform(state, auth_duid.clone(), editor, json!({"action":"authorize","url":redirect()})); redirect.set(String::new()); },
                            input { r#type: "text", autocomplete: "off", spellcheck: "false", maxlength: "8192", aria_label: "Адрес перенаправления Spotify", placeholder: snapshot.authorization.redirect_uri.unwrap_or_default(), value: "{redirect}", oninput: move |event| redirect.set(event.value()) }
                            button { class: "button secondary", r#type: "submit", disabled: (editor.busy)() || redirect().is_empty(), "Подключить" }
                        }
                    }
                }
            }
            }
        }
    }
}

#[component]
fn MusicTrack(
    state: ControlState,
    duid: String,
    editor: Editor,
    index: usize,
    track: Track,
    can_play: bool,
    can_queue: bool,
) -> Element {
    let add_duid = duid.clone();
    let add_uri = track.uri.clone();
    rsx! {
        li { class: "music-track-row",
            span { class: "music-track-index", "{index + 1}" }
            div { class: "music-track-copy", strong { title: "{track.name}", "{track.name}" } span { title: "{track.artists}", "{track.artists}" } small { class: "music-track-mobile-album", "{track.album}" } }
            span { class: "music-track-album", title: "{track.album}", "{track.album}" }
            span { class: "music-track-duration", if let Some(duration) = track.duration_ms { "{time_label(duration)}" } else { "—" } }
            div { class: "music-track-actions",
                button { class: "music-icon-button", disabled: !can_play, aria_label: "Включить {track.name}", title: "Играть", onclick: move |_| perform(state, duid.clone(), editor, json!({"action":"play","uri":track.uri})), Icon { name: "play", size: 16 } }
                button { class: "music-icon-button", disabled: !can_queue, aria_label: "Добавить в очередь {track.name}", title: "Добавить в очередь", onclick: move |_| perform(state, add_duid.clone(), editor, json!({"action":"queue_add","uri":add_uri})), Icon { name: "plus", size: 17 } }
                if let Some(url) = track.url { a { class: "music-icon-button", href: url, target: "_blank", rel: "noopener noreferrer", aria_label: "Открыть {track.name} в Spotify", title: "Открыть в Spotify", Icon { name: "external", size: 15 } } }
            }
        }
    }
}
