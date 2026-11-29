//! Resolve saved panel commands to the same operations available in a private chat.
use super::commands::{page_number, pages, Reply, PAGE};
use crate::api::ApiState;
use serde_json::Value;

fn action(value: &Value, duid: &str) -> Option<(&'static str, String)> {
    if value["duid"].as_str()? != duid {
        return None;
    }
    let path = value["path"]
        .as_str()?
        .strip_prefix(&format!("/devices/{duid}/"))?;
    let body = &value["body"];
    match path {
        "push-raw" => Some(("/say", body["eventText"].as_str()?.into())),
        "push-text" => Some(("/ask", body["eventText"].as_str()?.into())),
        "player" => {
            let cmd = match body["action"].as_str()? {
                "set_volume" => return Some(("/volume", body["volume"].as_u64()?.to_string())),
                "resume" => "/play",
                "pause" => "/pause",
                "stop" => "/stop",
                "next" => "/next",
                "previous" => "/previous",
                _ => return None,
            };
            Some((cmd, String::new()))
        }
        _ => None,
    }
}

pub(super) async fn list(
    api: &ApiState,
    duid: &str,
    args: &str,
    grants: &super::access::Grants,
) -> Result<Reply, String> {
    let entries = api
        .control
        .storage
        .list_control_values("favorite:", 200)
        .await
        .map_err(|_| "Хранилище избранного недоступно.")?;
    let entries: Vec<_> = entries
        .iter()
        .filter_map(|v| {
            let (cmd, args) = action(v, duid)?;
            grants.command(cmd, &args).then_some((
                v,
                cmd,
                uuid::Uuid::parse_str(v["id"].as_str()?).ok()?,
            ))
        })
        .collect();
    let page =
        page_number(args, entries.len()).ok_or("Откройте /favorites, чтобы выбрать команду.")?;
    let mut r = Reply::new(if entries.is_empty() {
        "У этой колонки нет избранных команд для Telegram."
    } else {
        "Избранные команды колонки"
    });
    for (v, cmd, id) in entries.iter().skip(page * PAGE).take(PAGE) {
        let kind = match *cmd {
            "/ask" => "Спросить в чате",
            "/say" => "Озвучить",
            _ => "Плеер",
        };
        r.keyboard.push(vec![(
            format!("{kind} · {}", v["label"].as_str().unwrap_or("Команда")),
            format!("/fav {}", id.simple()),
        )]);
    }
    pages(&mut r, "/favorites", page, entries.len());
    Ok(r)
}

pub(super) async fn get(api: &ApiState, duid: &str, args: &str) -> Option<(&'static str, String)> {
    let id = uuid::Uuid::parse_str(args).ok()?;
    let value = api
        .control
        .storage
        .get_control_value(&format!("favorite:{id}"))
        .await
        .ok()??;
    action(&value, duid)
}
