//! Actions are restricted to capabilities and discovery sessions reported by this station.
use serde_json::Value;

use super::{
    button, key, level, level_buttons, levels, page, ApiState, Reply, StationSummary, STALE,
};
use crate::smart_home::Action;

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn id(value: &Value) -> &str {
    value["id"].as_str().unwrap_or_default()
}

fn label(endpoint: &Value) -> String {
    let manufacturer = endpoint["manufacturer"].as_str().unwrap_or_default();
    let model = endpoint["model"].as_str().unwrap_or_default();
    let name = format!("{manufacturer} {model}");
    if name.trim().is_empty() {
        id(endpoint).to_owned()
    } else {
        name.trim().to_owned()
    }
}

fn candidate_key(session: &Value, candidate: &Value) -> Option<String> {
    if session["status"] != "awaiting_confirmation" {
        return None;
    }
    Some(key(&[
        "candidate",
        id(session),
        &session["callback_id"].as_u64()?.to_string(),
        id(candidate),
    ]))
}

fn endpoint_key(endpoint: &Value) -> String {
    key(&["endpoint", id(endpoint)])
}

fn ready(status: &Value, protocol: &str) -> bool {
    list(&status["protocols"])
        .iter()
        .any(|p| p["id"] == protocol && p["can_pair"] == true)
}

fn overview(
    status: &Value,
    name: &str,
    connected: bool,
    n: Option<&&str>,
) -> Result<Reply, String> {
    let mut reply = Reply::new(format!("Хаб · {name}"));
    if !connected {
        reply.text.push_str("\nКолонка офлайн.");
    } else if status["capability_received"] != true {
        reply
            .text
            .push_str("\nСтанция ещё не передала сведения о хабе.");
    }
    let session = &status["session"];
    if let Some(message) = session["message"].as_str() {
        reply.text.push_str(&format!("\n{message}"));
    }
    let active = matches!(
        session["status"].as_str(),
        Some("queued" | "searching" | "awaiting_confirmation" | "confirming" | "cancelling")
    );
    if active && connected {
        for candidate in list(&session["candidates"]) {
            if let Some(k) = candidate_key(session, candidate) {
                button(
                    &mut reply,
                    &format!("Найдено · {}", label(candidate)),
                    &format!("hub found {k}"),
                );
            }
        }
        if session["status"] != "cancelling" {
            button(
                &mut reply,
                "Отменить поиск",
                &format!("hub cancel {}", key(&["session", id(session)])),
            );
        }
    } else if connected {
        if ready(status, "zigbee") {
            button(&mut reply, "Искать новое устройство Zigbee", "hub zigbee");
        }
        if ready(status, "matter") {
            button(&mut reply, "Подключение Matter", "hub matter");
        }
    }
    let endpoints = list(&status["endpoints"]);
    reply
        .text
        .push_str(&format!("\nУстройств: {}", endpoints.len()));
    for e in page(&mut reply, endpoints, n, "hub p")? {
        let power = match e["on"].as_bool() {
            Some(true) => " · вкл",
            Some(false) => " · выкл",
            None => "",
        };
        button(
            &mut reply,
            &format!("{}{power}", label(e)),
            &format!("hub e {}", endpoint_key(e)),
        );
    }
    button(&mut reply, "Проверить состояние", "hub");
    if connected {
        button(&mut reply, "Запросить данные у колонки", "hub refresh");
    }
    button(&mut reply, "Умный дом", "");
    Ok(reply)
}

fn endpoint_view(endpoint: &Value, connected: bool) -> Reply {
    let k = endpoint_key(endpoint);
    let online = match endpoint["online"].as_bool() {
        Some(true) => "В сети",
        Some(false) => "Не в сети",
        None => "Состояние связи неизвестно",
    };
    let mut reply = Reply::new(format!(
        "{} · {}\n{}\n{online}",
        label(endpoint),
        endpoint["protocol"].as_str().unwrap_or_default(),
        id(endpoint)
    ));
    if let Some(on) = endpoint["on"].as_bool() {
        reply.text.push_str(if on {
            "\nВключено"
        } else {
            "\nВыключено"
        });
    }
    if connected && endpoint["can_toggle"] == true {
        reply.row(&[
            ("Включить", &format!("/home hub on {k}")),
            ("Выключить", &format!("/home hub off {k}")),
        ]);
    }
    let b = &endpoint["brightness"];
    if let Some(v) = b["value"].as_f64() {
        reply.text.push_str(&format!("\nЯркость: {v}"));
    }
    if connected && b["writable"] == true {
        if let (Some(min), Some(max)) = (b["min"].as_f64(), b["max"].as_f64()) {
            let step = b["step"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0);
            if min < max {
                reply.text.push_str(&format!(
                    "\nЯркость {min}…{max}. Точное значение: /home hub l {k} ЧИСЛО"
                ));
                level_buttons(
                    &mut reply,
                    &levels(min, max, step, b["value"].as_f64()),
                    "",
                    &format!("hub l {k}"),
                );
            }
        }
    }
    button(&mut reply, "Хаб колонки", "hub");
    reply
}

pub(super) fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &[&str],
) -> Result<Reply, String> {
    let status = api.registry.smart_home.status(&station.duid);
    let connected = api.registry.is_connected(&station.duid);
    let session = &status["session"];
    let action = match args {
        [] | ["p", _] => return overview(&status, &station.name, connected, args.get(1)),
        ["refresh"] => Action::Refresh,
        ["matter"] if ready(&status, "matter") => {
            let mut reply = Reply::new("В веб-пульте откройте «Умный дом рядом» → Matter и введите код устройства и данные Wi-Fi. Когда станция найдёт устройство, откройте результат здесь для подтверждения.");
            button(&mut reply, "Результат поиска", "hub");
            return Ok(reply);
        }
        ["zigbee"] if ready(&status, "zigbee") => Action::Start {
            protocol: "zigbee".into(),
            setup_code: None,
            ssid: None,
            password: None,
        },
        ["cancel", k]
            if session.is_object()
                && key(&["session", id(session)]) == *k
                && matches!(
                    session["status"].as_str(),
                    Some("queued" | "searching" | "awaiting_confirmation" | "confirming")
                ) =>
        {
            Action::Cancel {
                session_id: id(session).into(),
            }
        }
        [op @ ("found" | "join" | "skip"), k] => {
            let candidate = list(&session["candidates"])
                .iter()
                .find(|e| candidate_key(session, e).as_deref() == Some(*k))
                .ok_or(STALE)?;
            if *op == "found" {
                let mut reply = Reply::new(format!(
                    "{} · {}\n{}\nПодключить это устройство?",
                    label(candidate),
                    session["protocol"].as_str().unwrap_or_default(),
                    id(candidate)
                ));
                button(&mut reply, "Подключить", &format!("hub join {k}"));
                button(
                    &mut reply,
                    "Завершить без подключения",
                    &format!("hub skip {k}"),
                );
                button(&mut reply, "К хабу", "hub");
                return Ok(reply);
            }
            Action::Finish {
                session_id: id(session).into(),
                callback_id: session["callback_id"]
                    .as_u64()
                    .and_then(|v| v.try_into().ok())
                    .ok_or(STALE)?,
                endpoint_id: id(candidate).into(),
                decline: *op == "skip",
            }
        }
        ["e" | "on" | "off", k] | ["l", k, _] => {
            let endpoint = list(&status["endpoints"])
                .iter()
                .find(|e| endpoint_key(e) == *k)
                .ok_or(STALE)?;
            match args[0] {
                "e" => return Ok(endpoint_view(endpoint, connected)),
                "on" | "off" => Action::OnOff {
                    endpoint_id: id(endpoint).into(),
                    on: args[0] == "on",
                },
                "l" => Action::Brightness {
                    endpoint_id: id(endpoint).into(),
                    value: level(args[2]).ok_or("Нужно конечное число в диапазоне устройства.")?,
                },
                _ => unreachable!(),
            }
        }
        _ => return Err(STALE.into()),
    };
    let message = crate::smart_home_api::send(&api.registry, &station.duid, action)?;
    let mut reply = Reply::new(message);
    button(&mut reply, "Проверить результат", "hub");
    Ok(reply)
}
