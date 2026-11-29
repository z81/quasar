//! The Telegram dashboard uses the same exposed entities and service contracts as the web panel.
mod hub;

use std::collections::BTreeSet;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::commands::Reply;
use crate::{
    api::ApiState,
    home_assistant::{
        controls::{Action, ActionError, Control},
        Device, Entity, Snapshot,
    },
    stations::StationSummary,
};

const PAGE: usize = 7;
const STALE: &str = "Эта кнопка устарела. Откройте /home заново.";

pub(super) fn key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(&hash.finalize()[..8])
}

fn button(reply: &mut Reply, label: &str, args: &str) {
    let command = format!("/home {args}").trim_end().to_owned();
    let label: String = label.chars().take(72).collect();
    reply.row(&[(&label, &command)]);
}

fn page<'a, T>(
    reply: &mut Reply,
    items: &'a [T],
    number: Option<&&str>,
    route: &str,
) -> Result<&'a [T], String> {
    let n = number.unwrap_or(&"1").parse::<usize>().map_err(|_| STALE)?;
    let pages = items.len().div_ceil(PAGE).max(1);
    if !(1..=pages).contains(&n) {
        return Err(STALE.into());
    }
    if pages > 1 {
        reply.text.push_str(&format!("\nСтраница {n} из {pages}"));
        let mut nav = Vec::new();
        if n > 1 {
            nav.push(("←".into(), format!("/home {route} {}", n - 1)));
        }
        if n < pages {
            nav.push(("→".into(), format!("/home {route} {}", n + 1)));
        }
        reply.keyboard.push(nav);
    }
    Ok(&items[(n - 1) * PAGE..(n * PAGE).min(items.len())])
}

fn state(entity: &Entity) -> String {
    match entity.state.as_str() {
        "on" => "Включено".into(),
        "off" => "Выключено".into(),
        "unavailable" => "Недоступно".into(),
        "unknown" => "Нет данных".into(),
        value => format!("{value} {}", entity.unit.as_deref().unwrap_or(""))
            .trim_end()
            .into(),
    }
}

fn room_key(area: Option<&str>) -> String {
    match area {
        Some(name) => key(&["room", name]),
        None => key(&["unassigned"]),
    }
}

fn entity_key(source: &Snapshot, entity: &Entity) -> String {
    key(&["entity", &source.source, &entity.id])
}

fn control_key(source: &Snapshot, entity: &Entity, control: &Control) -> String {
    key(&["control", &source.source, &entity.id, &control.id])
}

fn writable(source: &Snapshot, entity: &Entity) -> bool {
    !source.stale
        && entity.category.as_deref() != Some("config")
        && !matches!(entity.state.as_str(), "unavailable" | "unknown")
}

fn entity_view(source: &Snapshot, device: &Device, entity: &Entity) -> Reply {
    let mut reply = Reply::new(format!(
        "{} · {}\n{}\n{}",
        device.area.as_deref().unwrap_or("Без комнаты"),
        source.source,
        entity.name,
        state(entity)
    ));
    if device.name != entity.name {
        reply
            .text
            .push_str(&format!("\nУстройство: {}", device.name));
    }
    for reading in &entity.readings {
        reply
            .text
            .push_str(&format!("\n{}: {}", reading.name, reading.value));
    }
    if source.stale {
        reply
            .text
            .push_str("\nПоказаны последние известные данные.");
    }
    if writable(source, entity) {
        for control in &entity.controls {
            let id = control_key(source, entity, control);
            if control.kind == "toggle" {
                reply.row(&[
                    ("Включить", &format!("/home set {id} on")),
                    ("Выключить", &format!("/home set {id} off")),
                ]);
            } else {
                button(&mut reply, &control.label, &format!("c {id}"));
            }
        }
    }
    button(
        &mut reply,
        "Обновить состояние",
        &format!("e {}", entity_key(source, entity)),
    );
    button(
        &mut reply,
        "К комнате",
        &format!("r {}", room_key(device.area.as_deref())),
    );
    reply
}

// Snap quick choices to the advertised grid; the upper endpoint can be off-grid (e.g. fans).
fn levels(min: f64, max: f64, step: f64, current: Option<f64>) -> Vec<f64> {
    let snap = |value: f64| (min + ((value - min) / step).round() * step).clamp(min, max);
    let mut values = vec![
        min,
        snap(min + (max - min) * 0.25),
        snap(min + (max - min) * 0.5),
        snap(min + (max - min) * 0.75),
        max,
    ];
    if let Some(v) = current {
        values.extend([snap(v - step), snap(v + step)]);
    }
    values.sort_by(f64::total_cmp);
    values.dedup();
    values
}

fn format_number(value: f64) -> String {
    let short = format!("{value:.6}");
    if short
        .parse::<f64>()
        .is_ok_and(|rounded| (value - rounded).abs() < 1e-10)
    {
        short.trim_end_matches('0').trim_end_matches('.').into()
    } else {
        value.to_string()
    }
}

fn level_buttons(reply: &mut Reply, values: &[f64], unit: &str, command: &str) {
    for chunk in values.chunks(3) {
        reply.keyboard.push(
            chunk
                .iter()
                .map(|v| {
                    (
                        format!("{} {unit}", format_number(*v)).trim_end().into(),
                        format!("/home {command} #{:x}", v.to_bits()),
                    )
                })
                .collect(),
        );
    }
}

fn level(input: &str) -> Option<f64> {
    let value = if let Some(bits) = input.strip_prefix('#') {
        f64::from_bits(u64::from_str_radix(bits, 16).ok()?)
    } else {
        input.replace(',', ".").parse().ok()?
    };
    value.is_finite().then_some(value)
}

fn control_view(
    source: &Snapshot,
    entity: &Entity,
    control: &Control,
    number: Option<&&str>,
) -> Result<Reply, String> {
    let id = control_key(source, entity, control);
    let mut reply = Reply::new(format!("{} · {}", entity.name, control.label));
    match control.kind {
        "select" => {
            for option in page(&mut reply, &control.options, number, &format!("c {id}"))? {
                let checked = if control.value == option.value.as_str() {
                    "✓ "
                } else {
                    ""
                };
                button(
                    &mut reply,
                    &format!("{checked}{}", option.label),
                    &format!("set {id} {}", key(&["option", &option.value])),
                );
            }
        }
        "range" => {
            let (min, max, step) = (
                control.min.ok_or(STALE)?,
                control.max.ok_or(STALE)?,
                control.step.ok_or(STALE)?,
            );
            let unit = control.unit.as_deref().unwrap_or("");
            if let Some(current) = control.value.as_f64() {
                reply
                    .text
                    .push_str(&format!("\nСейчас {} {unit}", format_number(current)));
            }
            reply.text.push_str(&format!(
                "\nДиапазон {min}…{max} {unit}, шаг {step}.\nТочное значение: /home set {id} ЧИСЛО"
            ));
            level_buttons(
                &mut reply,
                &levels(min, max, step, control.value.as_f64()),
                unit,
                &format!("set {id}"),
            );
        }
        _ => return Err(STALE.into()),
    }
    button(
        &mut reply,
        "К устройству",
        &format!("e {}", entity_key(source, entity)),
    );
    Ok(reply)
}

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &str,
) -> Result<Reply, String> {
    let words: Vec<_> = args.split_whitespace().collect();
    if let ["hub", rest @ ..] = words.as_slice() {
        return hub::handle(api, station, rest);
    }
    let mcp = &api.runtime.snapshot().mcp;
    let sources = mcp.dashboard().await;
    let entities = sources.iter().flat_map(|s| {
        s.devices
            .iter()
            .flat_map(move |d| d.entities.iter().map(move |e| (s, d, e)))
    });
    match words.as_slice() {
        [] | ["rooms"] | ["rooms", _] => {
            let rooms: Vec<_> = entities
                .map(|(_, d, _)| d.area.as_deref())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let mut reply = Reply::new("Умный дом");
            if sources.is_empty() {
                reply.text.push_str("\nHome Assistant не подключён.");
            } else if rooms.is_empty() {
                reply.text.push_str("\nНет опубликованных устройств.");
            }
            for source in sources.iter().filter(|s| s.stale) {
                reply
                    .text
                    .push_str(&format!("\n{}: данные устарели.", source.source));
            }
            for room in page(&mut reply, &rooms, words.get(1), "rooms")? {
                button(
                    &mut reply,
                    room.unwrap_or("Без комнаты"),
                    &format!("r {}", room_key(*room)),
                );
            }
            button(&mut reply, "Хаб колонки · Zigbee / Matter", "hub");
            button(&mut reply, "Обновить", "");
            Ok(reply)
        }
        ["r", id] | ["r", id, _] => {
            let room: Vec<_> = entities
                .filter(|(_, d, _)| room_key(d.area.as_deref()) == *id)
                .collect();
            let (_, d, _) = room.first().ok_or(STALE)?;
            let mut reply = Reply::new(d.area.as_deref().unwrap_or("Без комнаты"));
            for (s, _, e) in page(&mut reply, &room, words.get(2), &format!("r {id}"))? {
                let suffix = if sources.len() > 1 {
                    format!(" · {}", s.source)
                } else {
                    String::new()
                };
                let mark = if s.stale { " (устарело)" } else { "" };
                button(
                    &mut reply,
                    &format!("{} · {}{mark}{suffix}", e.name, state(e)),
                    &format!("e {}", entity_key(s, e)),
                );
            }
            button(&mut reply, "Все комнаты", "");
            Ok(reply)
        }
        ["e", id] => {
            let (s, d, e) = entities
                .into_iter()
                .find(|(s, _, e)| entity_key(s, e) == *id)
                .ok_or(STALE)?;
            Ok(entity_view(s, d, e))
        }
        ["c", id] | ["c", id, _] | ["set", id, _] => {
            let (s, e, control) = entities
                .filter(|(s, _, e)| writable(s, e))
                .flat_map(|(s, _, e)| e.controls.iter().map(move |c| (s, e, c)))
                .find(|(s, e, c)| control_key(s, e, c) == *id)
                .ok_or(STALE)?;
            if words[0] == "c" {
                return control_view(s, e, control, words.get(2));
            }
            let input = words[2];
            let value: Value = match (control.kind, input) {
                ("toggle", "on") => json!(true),
                ("toggle", "off") => json!(false),
                ("range", n) => {
                    json!(level(n).ok_or("Нужно конечное число в диапазоне устройства.")?)
                }
                ("select", option_id) => json!(
                    &control
                        .options
                        .iter()
                        .find(|o| key(&["option", &o.value]) == option_id)
                        .ok_or(STALE)?
                        .value
                ),
                _ => return Err(STALE.into()),
            };
            mcp.dashboard_action(&Action {
                source: s.source.clone(),
                entity_id: e.id.clone(),
                control: control.id.clone(),
                operational_only: true,
                value,
            })
            .await
            .map_err(|err| match err {
                ActionError::Invalid(reason) => reason,
                ActionError::Unavailable => "Home Assistant недоступен. Команда не отправлена.",
                ActionError::Unconfirmed => {
                    "Не удалось подтвердить команду. Проверьте состояние устройства перед повтором."
                }
            })?;
            let mut reply = Reply::new(format!(
                "{} · {}\nHome Assistant принял команду.",
                e.name, control.label
            ));
            button(
                &mut reply,
                "Проверить состояние",
                &format!("e {}", entity_key(s, e)),
            );
            Ok(reply)
        }
        _ => Err(STALE.into()),
    }
}
