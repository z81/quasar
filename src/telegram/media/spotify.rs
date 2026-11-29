use super::{array, button, field, label, page, pages, split, time, ApiState, Reply, PAGE};
use serde_json::{json, Value};
use std::collections::HashMap;

async fn read(
    api: &ApiState,
    duid: &str,
    op: &str,
    extra: Option<(&str, &str)>,
) -> Result<Value, String> {
    let query = std::iter::once(("op", op))
        .chain(extra)
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    api.runtime
        .snapshot()
        .remote
        .player_music(duid, &query, None)
        .await
        .map_err(|(_, e)| e)
}

fn track_id(value: &str) -> Result<&str, String> {
    let id = value.strip_prefix("spotify:track:").unwrap_or(value);
    if id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(id)
    } else {
        Err("Некорректный идентификатор трека Spotify.".into())
    }
}

fn track_label(track: &Value) -> String {
    [field(track, "name"), field(track, "artists")]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

fn action(name: &str, op: &str, id: &str) -> (String, String) {
    button(name, format!("spotify {op} {id}"))
}

fn back(reply: &mut Reply) {
    reply.row(&[("‹ Spotify", "/music spotify")]);
}

async fn status(api: &ApiState, duid: &str) -> Result<Reply, String> {
    let state = read(api, duid, "status", None).await?;
    let external = state["external"]["track"].is_object();
    let view = if external { &state["external"] } else { &state };
    let track = &view["track"];
    let mut reply = Reply::new(if external {
        format!("Spotify · на устройстве «{}»", field(view, "device_name"))
    } else {
        "Spotify".into()
    });
    if track.is_object() {
        reply.text.push_str(&format!(
            "\n{}\n{}",
            track_label(track),
            field(track, "album")
        ));
        if let Some(position) = view["position_ms"].as_u64() {
            reply.text.push_str(&format!(
                "\n{} / {}",
                time(position / 1000),
                time(track["duration_ms"].as_u64().unwrap_or(0) / 1000)
            ));
        }
        if let Ok(id) = track_id(field(track, "uri")) {
            // Telegram can preview public cover art even when the dashboard is LAN-only.
            let cover = field(view, "cover_url")
                .strip_prefix("https://i.scdn.co/image/")
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()));
            if let Some(key) = cover {
                reply
                    .text
                    .push_str(&format!("\nhttps://i.scdn.co/image/{key}"));
            } else {
                reply
                    .text
                    .push_str(&format!("\nhttps://open.spotify.com/track/{id}"));
            }
            if external {
                if view["can_transfer"] == true {
                    reply
                        .keyboard
                        .push(vec![action("Играть на колонке", "transfer", id)]);
                }
            } else {
                let (play_label, play_cmd) = if state["playing"] == true {
                    ("⏸ Пауза", "/pause")
                } else {
                    ("▶ Продолжить", "/play")
                };
                reply.row(&[("⏮", "/previous"), (play_label, play_cmd), ("⏭", "/next")]);
                if state["capabilities"]["seek"] == true {
                    reply.keyboard.push(vec![
                        action("−30 с", "rewind", id),
                        action("+30 с", "forward", id),
                    ]);
                }
                let mut modes = vec![];
                if state["capabilities"]["shuffle"] == true {
                    let (caption, op) = if state["shuffle"] == true {
                        ("Выкл. случайный порядок", "linear")
                    } else {
                        ("Перемешать", "shuffle")
                    };
                    modes.push(action(caption, op, id));
                }
                if state["capabilities"]["repeat"] == true {
                    let (caption, op) = match field(&state, "repeat") {
                        "context" => ("Повторить трек", "one"),
                        "track" => ("Без повтора", "norepeat"),
                        _ => ("Повторить очередь", "repeat"),
                    };
                    modes.push(action(caption, op, id));
                }
                if !modes.is_empty() {
                    reply.keyboard.push(modes);
                }
                reply.row(&[
                    ("Текст песни", "/music spotify lyrics"),
                    ("Исполнитель", "/music spotify artist"),
                    ("Похожие", "/music spotify related"),
                ]);
            }
            reply
                .keyboard
                .push(vec![action("Избранное", "favorite", id)]);
        }
    } else {
        reply.text.push_str(if state["source"] == "AirPlay" {
            "\nНа колонке играет AirPlay."
        } else {
            "\nСейчас нет трека."
        });
    }
    if state["authorization"]["connected"] == false {
        reply
            .text
            .push_str("\nПодключите аккаунт в разделе Spotify веб-пульта.");
    }
    reply.row(&[
        ("Поиск", "/music spotify search"),
        ("Очередь", "/music spotify queue"),
    ]);
    reply.row(&[("‹ Музыка", "/music")]);
    Ok(reply)
}

pub(super) async fn handle(api: &ApiState, duid: &str, args: &str) -> Result<Reply, String> {
    let (cmd, rest) = split(args);
    if cmd.is_empty() {
        return status(api, duid).await;
    }
    // Voice playback uses the same validated track action as a tap in search results.
    let found_uri;
    let (cmd, rest) = if cmd == "findplay" {
        if rest.is_empty() || rest.len() > 800 {
            return Err("Назовите исполнителя или трек Spotify.".into());
        }
        let results = read(api, duid, "search", Some(("q", rest))).await?;
        found_uri = array(&results, "tracks")
            .iter()
            .find_map(|item| track_id(field(item, "uri")).ok())
            .ok_or("Spotify не нашёл подходящих треков.")?
            .to_owned();
        ("play", found_uri.as_str())
    } else {
        (cmd, rest)
    };
    let mut reply = match cmd {
        "search" if rest.is_empty() => Reply::new(
            "Введите исполнителя или название, например /music spotify search Molchat Doma",
        ),
        "search" | "queue" | "related" => {
            if cmd == "search" && rest.len() > 800 {
                return Err("Сократите поисковый запрос.".into());
            }
            let value = read(api, duid, cmd, (cmd == "search").then_some(("q", rest))).await?;
            let tracks = array(&value, "tracks");
            let index = page(if cmd == "search" { "" } else { rest }, tracks.len())?;
            let mut r = Reply::new(match cmd {
                "queue" => "Очередь Spotify",
                "related" => "Похожие треки",
                _ => "Найденные треки",
            });
            if tracks.is_empty() {
                r.text.push_str("\nТреков нет.");
            }
            // Spotify search returns at most ten titles; its query needn't fit callback_data.
            let limit = if cmd == "search" { 10 } else { PAGE };
            for track in tracks.iter().skip(index * PAGE).take(limit) {
                if let Ok(id) = track_id(field(track, "uri")) {
                    r.keyboard
                        .push(vec![action(&label(&track_label(track)), "item", id)]);
                }
            }
            if cmd != "search" {
                pages(&mut r, &format!("spotify {cmd}"), index, tracks.len());
            }
            r
        }
        "item" | "favorite" => {
            let id = track_id(rest)?;
            let mut r = Reply::new(format!("Трек Spotify\nhttps://open.spotify.com/track/{id}"));
            r.keyboard.push(vec![
                action("▶ На колонке", "play", id),
                action("+ В очередь", "enqueue", id),
            ]);
            if cmd == "favorite" {
                let saved = read(
                    api,
                    duid,
                    "saved",
                    Some(("uri", &format!("spotify:track:{id}"))),
                )
                .await?;
                let (caption, op) = match saved["saved"].as_bool() {
                    Some(true) => ("Убрать из избранного", "unlike"),
                    Some(false) => ("В избранное", "like"),
                    None => return Err("Spotify не вернул состояние избранного.".into()),
                };
                r.keyboard.push(vec![action(caption, op, id)]);
            } else {
                r.keyboard.push(vec![action("Избранное", "favorite", id)]);
            }
            r
        }
        "artist" => {
            let value = read(api, duid, "artist", None).await?;
            let mut r = Reply::new(field(&value, "name"));
            let genres = array(&value, "genres")
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            if !genres.is_empty() {
                r.text.push_str(&format!("\n{genres}"));
            }
            if let Some(count) = value["followers"].as_u64() {
                r.text.push_str(&format!("\nПодписчики: {count}"));
            }
            r
        }
        "lyrics" => {
            let value = read(api, duid, "lyrics", None).await?;
            let text = if let Some(plain) = value["plain"].as_str().filter(|s| !s.trim().is_empty())
            {
                plain.to_string()
            } else {
                array(&value, "lines")
                    .iter()
                    .filter_map(|line| line["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            if text.is_empty() {
                Reply::new(value["message"].as_str().unwrap_or("Текста нет."))
            } else {
                let chars = text.chars().collect::<Vec<_>>();
                let count = chars.len().div_ceil(1800);
                let n = if rest.is_empty() {
                    1
                } else {
                    rest.parse::<usize>().unwrap_or(0)
                };
                if !(1..=count).contains(&n) {
                    return Err("Страница текста недоступна.".into());
                }
                let mut r = Reply::new(format!(
                    "Текст песни · {n}/{count}\n{}",
                    chars
                        .iter()
                        .skip((n - 1) * 1800)
                        .take(1800)
                        .collect::<String>()
                ));
                let mut nav = vec![];
                if n > 1 {
                    nav.push(button("←", format!("spotify lyrics {}", n - 1)));
                }
                if n < count {
                    nav.push(button("→", format!("spotify lyrics {}", n + 1)));
                }
                if !nav.is_empty() {
                    r.keyboard.push(nav);
                }
                r
            }
        }
        "transfer" | "play" | "enqueue" | "like" | "unlike" | "shuffle" | "linear" | "one"
        | "repeat" | "norepeat" | "forward" | "rewind" | "seek" => {
            let (key, position) = split(rest);
            let id = track_id(key)?;
            let uri = format!("spotify:track:{id}");
            if !matches!(cmd, "like" | "unlike") && !api.registry.is_connected(duid) {
                return Err("Колонка не подключена.".into());
            }
            let body = match cmd {
                "transfer" => json!({"action":"transfer","expected_uri":uri}),
                "play" => json!({"action":"play","uri":uri}),
                "enqueue" => json!({"action":"queue_add","uri":uri}),
                "like" | "unlike" => json!({"action":"save","uri":uri,"saved":cmd=="like"}),
                "shuffle" | "linear" => {
                    json!({"action":"shuffle","expected_uri":uri,"enabled":cmd=="shuffle"})
                }
                "one" | "repeat" | "norepeat" => {
                    json!({"action":"repeat","expected_uri":uri,"mode":match cmd{"one"=>"track","repeat"=>"context",_=>"off"}})
                }
                _ => {
                    let state = read(api, duid, "status", None).await?;
                    if state["track"]["uri"] != uri {
                        return Err("Трек сменился. Откройте Spotify заново.".into());
                    }
                    let duration = state["duration_ms"]
                        .as_i64()
                        .ok_or("Spotify не передал длительность.")?;
                    let pos = if cmd == "seek" {
                        position
                            .parse::<u64>()
                            .ok()
                            .and_then(|s| s.checked_mul(1000))
                            .and_then(|ms| i64::try_from(ms).ok())
                            .ok_or("Укажите позицию в секундах.")?
                    } else {
                        state["position_ms"]
                            .as_i64()
                            .ok_or("Позиция недоступна.")?
                            .saturating_add(if cmd == "forward" { 30_000 } else { -30_000 })
                            .clamp(0, duration.max(0))
                    };
                    json!({"action":"seek","expected_uri":uri,"position_ms":pos})
                }
            };
            api.runtime
                .snapshot()
                .remote
                .player_music(duid, &HashMap::new(), Some(&body))
                .await
                .map_err(|(_, e)| e)?;
            Reply::new("Spotify принял команду.")
        }
        _ => return Err("Откройте плеер командой /music spotify.".into()),
    };
    back(&mut reply);
    Ok(reply)
}
