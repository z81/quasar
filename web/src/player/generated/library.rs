use std::{collections::BTreeSet, rc::Rc};

use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::json;

use super::{endpoint, perform, Editor};
use crate::{api, controls::Select, icons::Icon, state::ControlState};

#[derive(Clone, Deserialize, PartialEq)]
pub(crate) struct Track {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(super) duration: u32,
    pub(super) playlists: Vec<String>,
}

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Style {
    pub(super) name: String,
    pub(super) prompt: String,
}

#[derive(Clone, Deserialize, PartialEq)]
struct RecentClip {
    id: String,
    prompt: String,
    duration: u32,
    aired_at: String,
    saved: bool,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
pub(crate) struct Collection {
    pub(crate) tracks: Vec<Track>,
    pub(super) styles: Vec<Style>,
    #[serde(default)]
    recent: Vec<RecentClip>,
}

impl Collection {
    pub(super) fn previous_radio_clip(&self, current: Option<&str>) -> Option<(&str, bool)> {
        self.recent.iter().find(|clip| Some(clip.id.as_str()) != current)
            .map(|clip| (clip.id.as_str(), clip.saved))
    }
}

pub(crate) async fn load(state: ControlState, duid: &str) -> Result<Collection, String> {
    api::get(state, &format!("{}?library=1", endpoint(duid))).await
}

#[component]
pub(super) fn Library(state: ControlState, editor: Editor, collection: Collection) -> Element {
    let mut filter = use_signal(String::new);
    let playlists = Rc::new(
        collection
            .tracks
            .iter()
            .flat_map(|track| track.playlists.iter().cloned())
            .collect::<BTreeSet<_>>(),
    );
    let mut selected = filter();
    if !playlists.contains(&selected) {
        selected.clear();
    }
    let options = std::iter::once((String::new(), "Все треки".to_owned()))
        .chain(playlists.iter().map(|name| (name.clone(), name.clone())))
        .collect::<Vec<_>>();
    let playback_disabled = (editor.busy)() || !state.can_send();
    let play_name = selected.clone();
    rsx! {
        document::Stylesheet { href: asset!("/assets/generated-library.css") }
        section { class: "gm-library", aria_labelledby: "gm-library-title",
            header { class: "gm-library-head",
                h3 { id: "gm-library-title", "Моя библиотека" }
                if !playlists.is_empty() {
                    div { class: "gm-library-tools",
                        Select {
                            label: "Выбор плейлиста".to_owned(), value: selected.clone(), options,
                            onchange: move |value: String| filter.set(value),
                        }
                        if !selected.is_empty() {
                            button {
                                r#type: "button", class: "qc-button gm-library-playlist", disabled: playback_disabled,
                                onclick: move |_| perform(state, editor, json!({"action":"play_playlist","playlist":play_name})),
                                Icon { name: "play", size: 16 } "Включить плейлист"
                            }
                        }
                    }
                }
            }
            if !collection.recent.is_empty() {
                details { class: "gm-dashboard",
                    summary { class: "qc-button", Icon { name: "history", size: 16 } "Недавно в AI-радио" }
                    ul { class: "gm-library-list",
                        for clip in collection.recent {
                            RecentRow { key: "{clip.id}", state, editor, clip }
                        }
                    }
                }
            }
            if collection.tracks.is_empty() {
                p { class: "gm-library-empty", "Пока нет сохранённых треков." }
            } else {
                ul { class: "gm-library-list",
                    for track in collection.tracks.into_iter()
                        .filter(|track| selected.is_empty() || track.playlists.contains(&selected)) {
                        TrackRow { key: "{track.id}", state, editor, track, playlists: playlists.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn RecentRow(state: ControlState, editor: Editor, clip: RecentClip) -> Element {
    let clock = js_sys::Date::new(&clip.aired_at.as_str().into());
    let when = format!("{:02}:{:02}", clock.get_hours(), clock.get_minutes());
    let label = if clip.saved { "Фрагмент сохранён".to_owned() } else { format!("Сохранить фрагмент {when}") };
    let icon = if clip.saved { "check" } else { "plus" };
    rsx! {
        li { class: "gm-library-track",
            span { class: "gm-library-time", "{when}" }
            span { class: "gm-library-name", title: clip.prompt.clone(), "{clip.prompt}" }
            span { class: "gm-library-time", "{clip.duration} с" }
            button { class: "qc-quiet gm-library-icon", r#type: "button",
                aria_label: label,
                title: if clip.saved { "Сохранено" } else { "Сохранить в библиотеку" },
                disabled: clip.saved || (editor.busy)(),
                onclick: move |_| perform(state,editor,json!({"action":"save_recent","track_id":clip.id})),
                Icon { name: icon, size: 18 }
            }
        }
    }
}

#[component]
fn TrackRow(
    state: ControlState,
    editor: Editor,
    track: Track,
    playlists: Rc<BTreeSet<String>>,
) -> Element {
    let mut playlist = use_signal(String::new);
    let mut open_playlists = use_signal(|| false);
    let mut confirm_delete = use_signal(|| false);
    let busy = (editor.busy)();
    let menu_id = format!("gm-track-menu-{}", track.id);
    let heading_id = format!("{menu_id}-title");
    let play_id = track.id.clone();
    let add_id = track.id.clone();
    let delete_id = track.id.clone();
    let download_url = format!("{}?download={}", endpoint(&(state.selected)()), track.id);
    let duration = format!("{}:{:02}", track.duration / 60, track.duration % 60);
    let target = playlist().trim().to_owned();
    let can_add = !busy && !target.is_empty() && !track.playlists.contains(&target);

    rsx! {
        li { class: "gm-library-track",
            button {
                class: "qc-quiet gm-library-icon gm-library-play", r#type: "button",
                aria_label: format!("Играть: {}", track.title), title: "Играть на колонке",
                disabled: busy || !state.can_send(),
                onclick: move |_| perform(state, editor, json!({"action":"play_track","track":play_id})),
                Icon { name: "play", size: 18 }
            }
            span { class: "gm-library-name", title: track.title.clone(), "{track.title}" }
            span { class: "gm-library-time", "{duration}" }
            button {
                class: "qc-quiet gm-library-icon", r#type: "button", title: "Действия с треком",
                aria_label: format!("Действия с треком {}", track.title), aria_haspopup: "dialog",
                "popovertarget": menu_id.clone(), onclick: move |_| { confirm_delete.set(false); open_playlists.set(false); },
                Icon { name: "more", size: 20 }
            }
            div {
                id: menu_id.clone(), class: "gm-track-menu", "popover": "auto",
                role: "dialog", aria_labelledby: heading_id.clone(),
                div { class: "gm-track-menu-head",
                    strong { id: heading_id, "{track.title}" }
                    button {
                        class: "qc-quiet gm-library-icon", r#type: "button", aria_label: "Закрыть действия с треком",
                        "popovertarget": menu_id, "popovertargetaction": "hide",
                        Icon { name: "close", size: 18 }
                    }
                }
                a {
                    class: "gm-track-action", href: download_url, download: format!("{}.mp3", track.title),
                    Icon { name: "file", size: 17 }
                    "Скачать MP3"
                }
                button {
                    class: "gm-track-action gm-track-playlists", r#type: "button",
                    aria_expanded: open_playlists(), onclick: move |_| open_playlists.toggle(),
                    Icon { name: "list", size: 17 } "Плейлисты"
                    span { class: "gm-track-disclosure", Icon { name: "chevron", size: 16 } }
                }
                if open_playlists() {
                    for name in playlists.iter() {
                        {
                            let included = track.playlists.contains(name);
                            let icon = if included { "check" } else { "plus" };
                            let action = if included { "remove_from_playlist" } else { "add_to_playlist" };
                            let label = if included { format!("Убрать из плейлиста «{name}»") } else { format!("Добавить в плейлист «{name}»") };
                            let playlist_name = name.clone();
                            let track_id = track.id.clone();
                            rsx! {
                                button {
                                    key: "{name}", class: "gm-track-action gm-track-membership", r#type: "button",
                                    aria_label: label, aria_pressed: included, disabled: busy,
                                    onclick: move |_| perform(state, editor, json!({"action":action,"track":track_id,"playlist":playlist_name})),
                                    span { "{name}" }
                                    Icon { name: icon, size: 16 }
                                }
                            }
                        }
                    }
                    form {
                        class: "gm-track-add", onsubmit: move |event| {
                            event.prevent_default();
                            if can_add {
                                perform(state, editor, json!({"action":"add_to_playlist","track":add_id,"playlist":target}));
                            }
                        },
                        input {
                            class: "qc-input", aria_label: "Название плейлиста", placeholder: "Новый плейлист",
                            maxlength: "100", value: playlist,
                            oninput: move |event| playlist.set(event.value()),
                        }
                        button {
                            class: "qc-quiet gm-library-icon", r#type: "submit", disabled: !can_add,
                            aria_label: "Добавить в плейлист", title: "Добавить в плейлист",
                            Icon { name: "plus", size: 17 }
                        }
                    }
                }
                button {
                    class: "gm-track-action gm-track-delete", r#type: "button", disabled: busy,
                    aria_expanded: confirm_delete(), onclick: move |_| confirm_delete.toggle(),
                    Icon { name: "trash", size: 17 } "Удалить трек"
                }
                if confirm_delete() {
                    div { class: "gm-track-confirm",
                        p { "Удалить «{track.title}» из библиотеки и всех плейлистов?" }
                        button {
                            class: "qc-button", r#type: "button",
                            onclick: move |_| confirm_delete.set(false), "Отмена"
                        }
                        button {
                            class: "qc-button gm-track-confirm-delete", r#type: "button", disabled: busy,
                            onclick: move |_| perform(state, editor, json!({"action":"delete_track","track":delete_id})),
                            "Удалить"
                        }
                    }
                }
            }
        }
    }
}
