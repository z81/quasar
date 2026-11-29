//! Station-scoped Telegram player. Callback arguments identify media independently
//! of its position in a queue or library, both of which may change between taps.
mod generated;
mod spoken;
mod spotify;

use serde_json::Value;

use super::commands::{self, split, Reply, PAGE};
use crate::{api::ApiState, music_sleep::Command, stations::StationSummary};

fn field<'a>(item: &'a Value, key: &str) -> &'a str {
    item[key].as_str().unwrap_or("")
}

fn array<'a>(item: &'a Value, key: &str) -> &'a [Value] {
    item[key].as_array().map(Vec::as_slice).unwrap_or_default()
}

fn label(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(55)
        .collect()
}

fn time(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

fn button(caption: impl Into<String>, args: impl AsRef<str>) -> (String, String) {
    (
        caption.into(),
        format!("/music {}", args.as_ref()).trim_end().into(),
    )
}

// Audio services assign each item a 16-byte hex ID. Pack it so chapter and
// playlist callbacks fit Telegram's 64-byte limit including the station tag.
pub(super) fn item_key(id: &str) -> Option<String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    (id.len() == 32)
        .then(|| hex::decode(id).ok())
        .flatten()
        .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
}

fn item_id(key: &str) -> Result<String, String> {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    URL_SAFE_NO_PAD
        .decode(key)
        .ok()
        .filter(|v| v.len() == 16)
        .map(hex::encode)
        .ok_or_else(|| "Некорректный идентификатор записи.".into())
}

// All library/search queries are single snapshots. Only the Telegram view is paged.
fn page(input: &str, entries: usize) -> Result<usize, String> {
    commands::page_number(input, entries)
        .ok_or_else(|| "Такой страницы уже нет. Откройте список заново.".into())
}

fn pages(reply: &mut Reply, args: &str, index: usize, len: usize) {
    commands::pages(reply, &format!("/music {args}"), index, len);
}

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &str,
) -> Result<Reply, String> {
    let (section, rest) = split(args);
    let duid = &station.duid;
    match section {
        "" => {
            let mut reply = Reply::new(format!("Музыка · {}", station.name));
            reply.row(&[
                ("Spotify", "/music spotify"),
                ("AI-музыка и радио", "/music ai"),
            ]);
            reply.row(&[
                ("Книги и подкасты", "/music books"),
                ("Таймер сна", "/music sleep"),
            ]);
            reply.row(&[("Сейчас на колонке", "/status")]);
            Ok(reply)
        }
        "ai" => generated::handle(api, duid, rest).await,
        "books" => spoken::handle(api, duid, rest).await,
        "spotify" => spotify::handle(api, duid, rest).await,
        "sleep" => sleep(api, duid, rest).await,
        _ => Err("Откройте музыкальное меню командой /music.".into()),
    }
}

async fn sleep(api: &ApiState, duid: &str, args: &str) -> Result<Reply, String> {
    let input = match args {
        "" => Command::Status,
        "off" => Command::Cancel,
        _ => {
            let (minutes, fade) = split(args);
            let duration_seconds = minutes.parse::<u32>().ok().filter(|n| (1..=1440).contains(n))
                .ok_or("Укажите от 1 до 1440 минут, например /music sleep 30 10 (затухание 10 секунд).")? * 60;
            let fade_seconds = if fade.is_empty() {
                None
            } else {
                Some(
                    fade.parse::<u32>()
                        .map_err(|_| "Затухание задаётся в секундах.")?,
                )
            };
            Command::Set {
                duration_seconds,
                fade_seconds,
            }
        }
    };
    let state = api
        .schedules
        .sleep
        .command(&api.registry, duid, input)
        .await
        .map_err(|e| e.to_string())?;
    let timer = &state["timer"];
    let message = if timer.is_null() {
        "Таймер сна выключен".into()
    } else if let Some(error) = timer["error"].as_str() {
        format!("Таймер сна · {error}")
    } else {
        format!(
            "До остановки музыки {} · затухание {} с",
            time(timer["remaining_ms"].as_u64().unwrap_or(0) / 1000),
            timer["fade_seconds"]
        )
    };
    let mut reply = Reply::new(format!(
        "{message}\nСвоё время: /music sleep 45. С затуханием 10 секунд: /music sleep 45 10."
    ));
    reply.row(&[
        ("15 мин", "/music sleep 15"),
        ("30 мин", "/music sleep 30"),
        ("1 час", "/music sleep 60"),
    ]);
    if !timer.is_null() {
        reply.row(&[("Отменить таймер", "/music sleep off")]);
    }
    reply.row(&[("‹ Музыка", "/music")]);
    Ok(reply)
}
