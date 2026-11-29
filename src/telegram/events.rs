mod options;

use super::commands::{page_number, pages, split, Reply, PAGE};
use crate::{
    api::ApiState,
    schedules::{Kind, MusicSource, ScheduleMusic},
    stations::StationSummary,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::json;

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &str,
) -> Result<Reply, String> {
    let (action, rest) = split(args);
    let (key, choice) = split(rest);
    let duid = &station.duid;
    let short = if key.len() == 22 {
        URL_SAFE_NO_PAD
            .decode(key)
            .ok()
            .and_then(|bytes| uuid::Uuid::from_slice(&bytes).ok())
    } else {
        uuid::Uuid::parse_str(key).ok()
    }
    .ok_or("Выберите запись в расписании.")?;
    let id = short.to_string();
    let key = short.simple();
    let item = api
        .schedules
        .item(duid, &id)
        .await
        .map_err(|e| e.to_string())?;
    let timer = item.kind == Kind::Timer;
    let back = match item.kind {
        Kind::Timer => "/timers",
        Kind::Alarm => "/alarms",
        Kind::Reminder => "/reminders",
    };
    let mut reply = match action {
        "show" => {
            let mut r = Reply::new(format!(
                "{} · {}\n{}",
                item.title,
                station.name,
                super::commands::schedule_line(&item)
            ));
            if timer {
                if item.status == "paused" {
                    r.row(&[("Продолжить", &format!("/ev go {key}"))]);
                }
                if item.status == "scheduled" {
                    r.row(&[("Приостановить", &format!("/ev hold {key}"))]);
                }
                if item.active_run_id.is_none() && (item.enabled || item.status == "paused") {
                    r.row(&[("Отменить таймер", &format!("/ev end {key}"))]);
                } else if item.active_run_id.is_none() {
                    r.row(&[("Запустить снова", &format!("/ev redo {key}"))]);
                }
            } else {
                options::buttons(&mut r, &item, &URL_SAFE_NO_PAD.encode(short.as_bytes()));
                if let Some(m) = &item.music {
                    r.text.push_str(&format!("\nМелодия · {}", m.title));
                }
                r.row(&[
                    ("Своя музыка", &format!("/ev ai {key}")),
                    ("Spotify", &format!("/ev sp {key}")),
                ]);
                r.row(&[("Штатный сигнал", &format!("/ev reset {key}"))]);
                let (title, act) = if item.enabled {
                    ("Выключить", "off")
                } else {
                    ("Включить", "on")
                };
                r.row(&[(title, &format!("/ev {act} {key}"))]);
            }
            r.row(&[("Удалить…", &format!("/ev del {key}"))]);
            r
        }
        "hold" | "go" | "end" | "redo" if timer => {
            let result = match action {
                "hold" => api.schedules.pause_timer(duid, &id).await,
                "go" => api.schedules.resume_timer(duid, &id).await,
                "end" => api.schedules.cancel_pending_timer(duid, &id).await,
                _ => api.schedules.restart_timer(duid, &id).await,
            }
            .map_err(|e| e.to_string())?;
            Reply::new(super::commands::schedule_line(&result))
        }
        "on" | "off" if !timer => {
            api.schedules
                .set_enabled(duid, &id, action == "on")
                .await
                .map_err(|e| e.to_string())?;
            Reply::new(if action == "on" {
                "Расписание включено."
            } else {
                "Расписание выключено."
            })
        }
        "del" => {
            let mut r = Reply::new(format!("Удалить «{}»?", item.title));
            r.row(&[
                ("Удалить", &format!("/ev yes {key}")),
                ("Оставить", &format!("/ev show {key}")),
            ]);
            r
        }
        "yes" => {
            (if timer {
                api.schedules.delete_timer(duid, &id).await
            } else {
                api.schedules.delete(duid, &id).await
            })
            .map_err(|e| e.to_string())?;
            Reply::new("Запись удалена.")
        }
        "ai" | "m" if !timer => {
            // A compact UUID and a track fingerprint fit in one station-bound Telegram button.
            let data =
                crate::generated_music::invoke(api, duid, "generated_music_library", json!({}))
                    .await
                    .map_err(|(_, e)| e)?;
            let tracks = data["tracks"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            let sig =
                |track: &serde_json::Value| super::home::key(&[track["id"].as_str().unwrap_or("")]);
            if action == "m" {
                let track = tracks
                    .iter()
                    .find(|t| sig(t) == choice)
                    .ok_or("Трек удалён из библиотеки.")?;
                set_music(
                    api,
                    duid,
                    &id,
                    Some(ScheduleMusic {
                        source: MusicSource::Generated,
                        track_id: track["id"].as_str().unwrap_or("").into(),
                        title: track["title"].as_str().unwrap_or("").into(),
                    }),
                )
                .await?
            } else {
                let page = page_number(choice, tracks.len()).ok_or("Откройте список заново.")?;
                let mut r = Reply::new(if tracks.is_empty() {
                    "Библиотека пуста."
                } else {
                    "Выберите мелодию из библиотеки"
                });
                let short_schedule = URL_SAFE_NO_PAD.encode(short.as_bytes());
                for t in tracks.iter().skip(page * PAGE).take(PAGE) {
                    r.row(&[(
                        t["title"].as_str().unwrap_or("Трек"),
                        &format!("/ev m {short_schedule} {}", sig(t)),
                    )]);
                }
                pages(&mut r, &format!("/ev ai {key}"), page, tracks.len());
                r
            }
        }
        "sp" if !timer && choice.is_empty() => Reply::new(format!(
            "Скопируйте команду и добавьте ссылку на трек из Spotify:\n/ev sp {key} ССЫЛКА"
        )),
        "sp" if !timer => {
            let track = choice
                .strip_prefix("spotify:track:")
                .or_else(|| {
                    choice
                        .strip_prefix("https://open.spotify.com/track/")
                        .map(|path| path.split('?').next().unwrap_or(path))
                })
                .unwrap_or(choice);
            set_music(
                api,
                duid,
                &id,
                Some(ScheduleMusic {
                    source: MusicSource::Spotify,
                    track_id: format!("spotify:track:{track}"),
                    title: format!("Spotify · {track}"),
                }),
            )
            .await?
        }
        "reset" if !timer => set_music(api, duid, &id, None).await?,
        _ if !timer => {
            options::handle(
                api,
                &item,
                &URL_SAFE_NO_PAD.encode(short.as_bytes()),
                action,
                choice,
            )
            .await?
        }
        _ => return Err("Откройте запись расписания заново.".into()),
    };
    reply.row(&[("‹ К списку", back)]);
    Ok(reply)
}

async fn set_music(
    api: &ApiState,
    duid: &str,
    id: &str,
    music: Option<ScheduleMusic>,
) -> Result<Reply, String> {
    let item = api
        .schedules
        .set_music(duid, id, music)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Reply::new(format!(
        "{} · {}",
        item.title,
        item.music
            .as_ref()
            .map_or("Штатный сигнал", |m| m.title.as_str())
    )))
}
