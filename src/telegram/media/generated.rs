use super::{
    array, button, field, item_id, item_key, label, page, pages, split, time, ApiState, Reply, PAGE,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

async fn invoke(api: &ApiState, duid: &str, name: &str, args: Value) -> Result<Value, String> {
    crate::generated_music::invoke(api, duid, name, args)
        .await
        .map_err(|(_, e)| e)
}

async fn library(api: &ApiState, duid: &str) -> Result<Value, String> {
    invoke(api, duid, "generated_music_library", json!({})).await
}

// Playlist and style names may be arbitrary Unicode strings. Never place a name
// or a private stream identifier verbatim into callback_data.
fn fingerprint(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(&Sha256::digest(value.as_bytes())[..8])
}
fn playlists(data: &Value) -> BTreeSet<&str> {
    array(data, "tracks")
        .iter()
        .flat_map(|t| array(t, "playlists"))
        .filter_map(Value::as_str)
        .collect()
}
fn ai_button(name: impl Into<String>, cmd: &str, args: &str) -> (String, String) {
    button(name, format!("ai {cmd} {args}"))
}
fn back(r: &mut Reply) {
    r.row(&[("‹ AI-музыка", "/music ai")]);
}

fn now(state: &Value) -> Reply {
    let state_label = match field(state, "state") {
        "playing" => "Играет",
        "paused" => "На паузе",
        "preparing" => "Генерация",
        "buffering" => "Загрузка",
        "finished" => "Завершено",
        "error" => "Ошибка",
        _ => "Остановлено",
    };
    let mut r = Reply::new(format!("AI-музыка · {state_label}"));
    let title = state["current_title"]
        .as_str()
        .or(state["prompt"].as_str())
        .unwrap_or("");
    if !title.is_empty() {
        r.text.push_str(&format!("\n{title}"));
    }
    if let Some(reason) = state["error"].as_str() {
        r.text.push_str(&format!("\n{reason}"));
    }
    if state["configured"] == false {
        r.text.push_str("\nStable Audio не подключён.");
    }
    if let Some(id) = state["id"].as_str() {
        let session = fingerprint(id);
        let mut row = vec![];
        match field(state, "state") {
            "playing" | "buffering" => row.push(ai_button("⏸", "pause", &session)),
            "paused" | "finished" => row.push(ai_button("▶", "resume", &session)),
            _ => {}
        }
        if matches!(
            field(state, "state"),
            "playing" | "preparing" | "buffering" | "paused"
        ) {
            row.push(ai_button("Стоп", "stop", &session));
        }
        if !row.is_empty() {
            r.keyboard.push(row);
        }
        if let Some(key) = item_key(field(state, "current_id")) {
            r.keyboard
                .push(vec![ai_button("Сохранить трек", "save", &key)]);
        }
    }
    r.row(&[
        ("Создать трек", "/music ai generate"),
        ("Включить радио", "/music ai radio"),
    ]);
    r.row(&[
        ("Мои треки", "/music ai tracks"),
        ("Плейлисты", "/music ai lists"),
    ]);
    r.row(&[
        ("Стили радио", "/music ai styles"),
        ("Недавний эфир", "/music ai recent"),
    ]);
    r.row(&[("‹ Музыка", "/music")]);
    r
}

pub(super) async fn handle(api: &ApiState, duid: &str, args: &str) -> Result<Reply, String> {
    let (cmd, rest) = split(args);
    let (key, param) = split(rest);
    let mut r = match cmd {
        "" => {
            return Ok(now(
                &invoke(api, duid, "generated_music_status", json!({})).await?
            ))
        }
        "radio" | "generate" => {
            if rest.is_empty() {
                Reply::new(if cmd == "radio" {
                    "Опишите эфир, например /radio ночной джаз без вокала. Длина каждого трека в секундах: /music ai radio 60 | ночной джаз"
                } else {
                    "Опишите трек, например /generate мелодия на фортепиано. Длина в секундах: /music ai generate 60 | мелодия на фортепиано"
                })
            } else {
                let arguments = if let Some((duration, prompt)) = rest.split_once('|') {
                    let seconds = duration
                        .trim()
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (10..=120).contains(n))
                        .ok_or("Длина трека от 10 до 120 секунд.")?;
                    json!({"prompt": prompt.trim(), "duration": seconds})
                } else {
                    json!({"prompt": rest})
                };
                invoke(
                    api,
                    duid,
                    if cmd == "radio" {
                        "start_music_radio"
                    } else {
                        "generate_music"
                    },
                    arguments,
                )
                .await?;
                Reply::new("Описание принято, музыка готовится.")
            }
        }
        "pause" | "resume" | "stop" => {
            let state = invoke(api, duid, "generated_music_status", json!({})).await?;
            let session = state["id"]
                .as_str()
                .filter(|id| fingerprint(id) == key)
                .ok_or("Сеанс сменился. Откройте AI-музыку заново.")?;
            let name = match cmd {
                "pause" => "pause_generated_music",
                "resume" => "resume_generated_music",
                _ => "stop_music_radio",
            };
            let state = invoke(api, duid, name, json!({"expected_session":session})).await?;
            return Ok(now(&state));
        }
        "tracks" | "recent" | "styles" | "lists" => {
            let data = library(api, duid).await?;
            let mut r = Reply::new(match cmd {
                "tracks" => "Мои треки",
                "recent" => "Недавний эфир",
                "styles" => "Стили AI-радио",
                _ => "Плейлисты",
            });
            let mut rows = vec![];
            match cmd {
                "lists" => {
                    for name in playlists(&data) {
                        rows.push(ai_button(label(name), "list", &fingerprint(name)));
                    }
                }
                "styles" => {
                    for style in array(&data, "styles") {
                        let name = field(style, "name");
                        rows.push(ai_button(label(name), "style", &fingerprint(name)));
                    }
                }
                _ => {
                    for item in array(&data, cmd) {
                        if let Some(key) = item_key(field(item, "id")) {
                            let title = if cmd == "tracks" {
                                field(item, "title")
                            } else {
                                field(item, "prompt")
                            };
                            rows.push(ai_button(
                                label(title),
                                if cmd == "tracks" { "track" } else { "clip" },
                                &key,
                            ));
                        }
                    }
                }
            }
            if rows.is_empty() {
                r.text.push_str("\nПока пусто.");
            }
            let index = page(rest, rows.len())?;
            let count = rows.len();
            for row in rows.into_iter().skip(index * PAGE).take(PAGE) {
                r.keyboard.push(vec![row]);
            }
            pages(&mut r, &format!("ai {cmd}"), index, count);
            if cmd == "styles" {
                r.row(&[
                    ("Сохранить стиль", "/music ai newstyle"),
                    ("Изменить эфир", "/music ai change"),
                ]);
            }
            r
        }
        "track" | "clip" => {
            let id = item_id(key)?;
            let data = library(api, duid).await?;
            let item = array(&data, if cmd == "track" { "tracks" } else { "recent" })
                .iter()
                .find(|v| v["id"] == id)
                .ok_or("Фрагмент больше не в библиотеке.")?;
            let mut r = Reply::new(
                format!(
                    "{}\n{} · {}",
                    field(item, "title"),
                    field(item, "prompt"),
                    time(item["duration"].as_f64().unwrap_or(0.) as u64)
                )
                .trim()
                .to_owned(),
            );
            if cmd == "track" {
                r.keyboard.push(vec![
                    ai_button("▶ На колонке", "play", key),
                    ai_button("Плейлисты", "edit", key),
                ]);
                r.keyboard.push(vec![
                    ai_button("Скачать MP3", "mp3", key),
                    ai_button("Удалить…", "remove", key),
                ]);
            } else if item["saved"] == true {
                r.keyboard
                    .push(vec![ai_button("Открыть сохранённый трек", "track", key)]);
            } else {
                r.keyboard
                    .push(vec![ai_button("Сохранить фрагмент", "keep", key)]);
            }
            r
        }
        "collect" => {
            let id = item_id(key)?;
            invoke(api, duid, "save_generated_track", json!({"preview_id":id})).await?;
            let mut r = Reply::new("Трек сохранён в вашей библиотеке.");
            r.keyboard
                .push(vec![ai_button("Открыть трек", "track", key)]);
            r
        }
        "mp3" | "listen" => {
            let id = item_id(key)?;
            let bytes = api
                .runtime
                .snapshot()
                .remote
                .generated_track_audio(duid, &id)
                .await
                .ok_or("Аудиофайл недоступен.")?;
            let mut r = Reply::new(if cmd == "listen" {
                "Ваш сгенерированный трек"
            } else {
                "Сохранённый трек"
            });
            r.attachment = Some(super::super::commands::Attachment {
                filename: format!("quasar-{id}.mp3"),
                mime: "audio/mpeg".into(),
                bytes,
            });
            if cmd == "listen" {
                r.keyboard
                    .push(vec![ai_button("Сохранить в библиотеку", "collect", key)]);
            } else {
                r.keyboard.push(vec![ai_button("‹ К треку", "track", key)]);
            }
            r
        }
        "edit" | "+" | "-" | "add" => {
            let id = item_id(key)?;
            let data = library(api, duid).await?;
            let item = array(&data, "tracks")
                .iter()
                .find(|v| v["id"] == id)
                .ok_or("Трек больше не в библиотеке.")?;
            let names = playlists(&data);
            if cmd == "edit" {
                let mut r = Reply::new(format!(
                    "Плейлисты · {}\nНовый: /music ai add {key} название",
                    field(item, "title")
                ));
                let index = page(param, names.len())?;
                for name in names.iter().skip(index * PAGE).take(PAGE) {
                    let included = array(item, "playlists").iter().any(|p| p == *name);
                    let op = if included { "-" } else { "+" };
                    r.keyboard.push(vec![button(
                        format!("{op} {}", label(name)),
                        format!("ai {op} {key} {}", fingerprint(name)),
                    )]);
                }
                pages(&mut r, &format!("ai edit {key}"), index, names.len());
                r.keyboard.push(vec![ai_button("‹ К треку", "track", key)]);
                return Ok(r);
            }
            let name = if cmd == "add" {
                param
            } else {
                names
                    .into_iter()
                    .find(|n| fingerprint(n) == param)
                    .ok_or("Плейлист больше не существует.")?
            };
            if name.is_empty() {
                return Err("Укажите название плейлиста.".into());
            }
            invoke(
                api,
                duid,
                if cmd == "-" {
                    "remove_generated_from_playlist"
                } else {
                    "add_generated_to_playlist"
                },
                json!({"track":id,"playlist":name}),
            )
            .await?;
            let mut r = Reply::new(format!("Плейлист обновлён · {name}"));
            r.keyboard.push(vec![ai_button("‹ К треку", "track", key)]);
            r
        }
        "list" | "playlist" => {
            let data = library(api, duid).await?;
            let name = playlists(&data)
                .into_iter()
                .find(|n| fingerprint(n) == key)
                .ok_or("Плейлист больше не существует.")?;
            if cmd == "playlist" {
                invoke(
                    api,
                    duid,
                    "play_generated_playlist",
                    json!({"playlist":name}),
                )
                .await?;
                Reply::new(format!("Включаю плейлист «{name}»."))
            } else {
                let tracks: Vec<_> = array(&data, "tracks")
                    .iter()
                    .filter(|t| array(t, "playlists").iter().any(|v| v == name))
                    .collect();
                let index = page(param, tracks.len())?;
                let mut r = Reply::new(format!("Плейлист · {name}"));
                r.keyboard
                    .push(vec![ai_button("▶ Играть всё", "playlist", key)]);
                for t in tracks.iter().skip(index * PAGE).take(PAGE) {
                    if let Some(id) = item_key(field(t, "id")) {
                        r.keyboard
                            .push(vec![ai_button(label(field(t, "title")), "track", &id)]);
                    }
                }
                pages(&mut r, &format!("ai list {key}"), index, tracks.len());
                r
            }
        }
        "style" | "air" | "tune" | "rmstyle" | "delstyle" => {
            let data = library(api, duid).await?;
            let style = array(&data, "styles")
                .iter()
                .find(|v| fingerprint(field(v, "name")) == key)
                .ok_or("Стиль больше не в библиотеке.")?;
            let name = field(style, "name");
            let prompt = field(style, "prompt");
            match cmd {
                "style" => {
                    let mut r = Reply::new(format!("{name}\n{prompt}"));
                    r.keyboard.push(vec![
                        ai_button("Включить радио", "air", key),
                        ai_button("Применить к эфиру", "tune", key),
                    ]);
                    r.keyboard
                        .push(vec![ai_button("Удалить стиль…", "rmstyle", key)]);
                    r
                }
                "rmstyle" => {
                    let mut r = Reply::new(format!("Удалить стиль «{name}»?"));
                    r.keyboard.push(vec![
                        ai_button("Удалить", "delstyle", key),
                        ai_button("Отмена", "style", key),
                    ]);
                    r
                }
                "delstyle" => {
                    invoke(api, duid, "delete_radio_style", json!({"name":name})).await?;
                    Reply::new("Стиль удалён.")
                }
                _ => {
                    invoke(
                        api,
                        duid,
                        if cmd == "air" {
                            "start_music_radio"
                        } else {
                            "change_music_radio_style"
                        },
                        json!({"prompt":prompt}),
                    )
                    .await?;
                    Reply::new(format!("Стиль эфира · {name}"))
                }
            }
        }
        "newstyle" | "change" => {
            if rest.is_empty() {
                Reply::new(if cmd == "change" {
                    "Введите новое описание: /music ai change ночной джаз"
                } else {
                    "Введите /music ai newstyle Название | описание музыки"
                })
            } else if cmd == "change" {
                invoke(
                    api,
                    duid,
                    "change_music_radio_style",
                    json!({"prompt":rest}),
                )
                .await?;
                Reply::new("Стиль следующих треков обновлён.")
            } else {
                let (name, prompt) = rest
                    .split_once('|')
                    .ok_or("Введите название и описание через |.")?;
                invoke(
                    api,
                    duid,
                    "save_radio_style",
                    json!({"name":name.trim(),"prompt":prompt.trim()}),
                )
                .await?;
                Reply::new("Стиль сохранён.")
            }
        }
        "save" => {
            let id = item_id(key)?;
            if param.is_empty() {
                Reply::new(format!("Название трека: /music ai save {key} название"))
            } else {
                invoke(
                    api,
                    duid,
                    "save_generated_track",
                    json!({"expected_id":id,"title":param}),
                )
                .await?;
                Reply::new("Трек сохранён.")
            }
        }
        "play" | "keep" | "remove" | "delete" => {
            let id = item_id(key)?;
            match cmd {
                "remove" => {
                    let mut r = Reply::new("Удалить сохранённый трек из библиотеки и плейлистов?");
                    r.keyboard.push(vec![
                        ai_button("Удалить", "delete", key),
                        ai_button("Отмена", "track", key),
                    ]);
                    r
                }
                "keep" => {
                    invoke(api, duid, "save_recent_radio_track", json!({"track_id":id})).await?;
                    Reply::new("Фрагмент сохранён.")
                }
                "delete" => {
                    invoke(api, duid, "delete_generated_track", json!({"track":id})).await?;
                    Reply::new("Трек удалён.")
                }
                _ => {
                    invoke(api, duid, "play_generated_track", json!({"track":id})).await?;
                    Reply::new("Включаю трек на колонке.")
                }
            }
        }
        _ => return Err("Откройте AI-музыку командой /music ai.".into()),
    };
    back(&mut r);
    Ok(r)
}
