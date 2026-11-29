//! Read-only station information and audio previews in the owner's chat.
use super::commands::{page_number, pages, split, Attachment, Reply, PAGE};
use crate::{api::ApiState, device_tools, stations::StationSummary, system_sounds, tts_library};
use sha2::{Digest, Sha256};

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &str,
) -> Result<Reply, String> {
    let (action, rest) = split(args);
    let mut reply = match action {
        "" => {
            let mut reply = Reply::new(format!("Колонка · {}", station.name));
            reply.row(&[
                ("Состояние", "/station state"),
                ("Показатели", "/station metrics"),
            ]);
            reply.row(&[
                ("Звуки прошивки", "/station sounds"),
                ("Примеры голосов", "/station voices"),
            ]);
            reply.row(&[("Bluetooth", "/station bt"), ("Журналы", "/station logs")]);
            reply.row(&[("Анимации", "/anim")]);
            return Ok(reply);
        }
        "state" if rest.is_empty() => {
            let connected = api.registry.is_connected(&station.duid);
            let mut text = format!(
                "{} · {}\nПодключение к Quasar · {}",
                station.name,
                station.platform,
                if connected {
                    "есть"
                } else {
                    "отключена"
                }
            );
            if let Ok(status) = api.dnd.status(&station.duid).await {
                text.push_str(&format!(
                    "\nЧасовой пояс · {}\nНе беспокоить · {}",
                    status.timezone,
                    match status.delivery.confirmed_enabled.filter(|_| connected) {
                        Some(true) => "включено",
                        Some(false) => "выключено",
                        None => "нет подтверждения колонки",
                    }
                ));
            }
            if let Some(state) = api
                .registry
                .sound_capability(&station.duid)
                .and_then(|(_, cap)| cap.reported())
            {
                text.push_str(if state["enabled"] == true {
                    "\nЭквалайзер · включён"
                } else {
                    "\nЭквалайзер · выключен"
                });
            }
            let mut reply = Reply::new(text);
            reply.row(&[("Плеер", "/status"), ("Дисплей и подсветка", "/anim")]);
            reply
        }
        "metrics" if rest.is_empty() => {
            let target = device_tools::station_target(api, station).await?;
            let (m, _) = device_tools::collect_metrics(&target).await?;
            let mut rows = vec![format!("{} · системные показатели", station.name)];
            for (name, value, unit) in [
                ("Процессор", m.cpu_percent, "%"),
                ("Температура", m.temperature_c, " °C"),
                ("Нагрузка за минуту", m.load, ""),
                ("Wi-Fi", m.wifi_dbm, " дБм"),
            ] {
                if let Some(v) = value {
                    rows.push(format!("{name} · {v}{unit}"));
                }
            }
            for (name, used, total) in [
                ("Память", m.memory_used_mb, m.memory_total_mb),
                ("Диск", m.disk_used_mb, m.disk_total_mb),
            ] {
                if let (Some(used), Some(total)) = (used, total) {
                    rows.push(format!("{name} · {used:.0} из {total:.0} МиБ"));
                }
            }
            if let Some(seconds) = m.uptime_seconds {
                let minutes = seconds as u64 / 60;
                rows.push(format!(
                    "Без перезагрузки · {} д {} ч {} мин",
                    minutes / 1440,
                    (minutes / 60) % 24,
                    minutes % 60
                ));
            }
            Reply::new(rows.join("\n"))
        }
        "bt" => bluetooth(api, station, rest).await?,
        "logs" => journal(api, station, rest).await?,
        "voices" | "voice" => voices(api, action, rest).await?,
        "sounds" | "sound" | "original" => sounds(api, station, action, rest).await?,
        _ => return Err("Выберите раздел в /station".into()),
    };
    reply.row(&[("‹ Колонка", "/station")]);
    Ok(reply)
}

// Identifiers shown by a specific provider can contain long strings and non-ASCII names.
fn key(scope: &str, id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(scope.as_bytes());
    hash.update([0]);
    hash.update(id.as_bytes());
    hex::encode(&hash.finalize()[..10])
}

async fn voices(api: &ApiState, action: &str, args: &str) -> Result<Reply, String> {
    let ctx = api.runtime.snapshot();
    let (Some(base), Some(url)) = (&ctx.local_tts, &ctx.config.local_tts_url) else {
        return Err("Локальный сервер озвучки ещё не настроен".into());
    };
    let scope = tts_library::namespace(url);
    let (voices, warning) = tts_library::catalog(&api.storage, &ctx, base, &scope)
        .await
        .map_err(|(_, e)| e)?;
    if let Some(message) = warning {
        return Err(message.into());
    }
    let mut list: Vec<_> = voices
        .iter()
        .filter(|v| v["available"] == true)
        .filter_map(|v| {
            let id = v["id"].as_str()?;
            Some((id, v["name"].as_str().unwrap_or(id)))
        })
        .collect();
    list.sort_by(|a, b| a.1.cmp(b.1).then(a.0.cmp(b.0)));
    if action == "voice" {
        let &(id, label) = list
            .iter()
            .find(|(id, _)| key(&scope, id) == args)
            .ok_or("Голос больше не доступен. Откройте /station voices")?;
        let bytes = tts_library::voice_sample(base, &ctx.config.local_tts_model, id)
            .await
            .map_err(|_| "Сервер озвучки не вернул пример голоса")?;
        let mut reply = Reply::new(format!("Пример голоса · {label}"));
        reply.attachment = Some(Attachment {
            filename: "voice.wav".into(),
            mime: "audio/wav".into(),
            bytes,
        });
        reply.row(&[("‹ Голоса", "/station voices")]);
        return Ok(reply);
    }
    let page = page_number(args, list.len()).ok_or("Страница голосов недоступна")?;
    let mut reply = Reply::new(if list.is_empty() {
        "Библиотека голосов пуста"
    } else {
        "Выберите голос, чтобы послушать пример"
    });
    for &(id, label) in list.iter().skip(page * PAGE).take(PAGE) {
        let label: String = label.chars().take(80).collect();
        reply.row(&[(&label, &format!("/station voice {}", key(&scope, id)))]);
    }
    pages(&mut reply, "/station voices", page, list.len());
    Ok(reply)
}

async fn sounds(
    api: &ApiState,
    station: &StationSummary,
    action: &str,
    args: &str,
) -> Result<Reply, String> {
    let target = device_tools::station_target(api, station).await?;
    let mut list = system_sounds::sounds(&target).await.map_err(|(_, e)| e)?;
    list.sort_by(|a, b| a.group.cmp(&b.group).then(a.name.cmp(&b.name)));
    if action != "sounds" {
        let sound = list
            .iter()
            .find(|sound| key(&sound.group, &sound.name) == args)
            .ok_or("Звук больше не доступен. Откройте /station sounds")?;
        let original = action == "original";
        let (bytes, mime) = system_sounds::read_sound(&target, &sound.group, &sound.name, original)
            .await
            .map_err(|(_, _)| "Не удалось прочитать аудиофайл с колонки")?;
        let mut reply = Reply::new(format!(
            "{} · {}/{}",
            if original {
                "Оригинал"
            } else {
                "Системный звук"
            },
            sound.group,
            sound.name
        ));
        reply.attachment = Some(Attachment {
            filename: sound.name.clone(),
            mime: mime.into(),
            bytes,
        });
        if sound.custom && !original {
            reply.row(&[("Послушать оригинал", &format!("/station original {args}"))]);
        }
        reply.row(&[("‹ Звуки", "/station sounds")]);
        return Ok(reply);
    }
    let page = page_number(args, list.len()).ok_or("Страница звуков недоступна")?;
    let mut reply = Reply::new(if list.is_empty() {
        "Прошивка не вернула системные звуки"
    } else {
        "Выберите системный звук для прослушивания"
    });
    for sound in list.iter().skip(page * PAGE).take(PAGE) {
        reply.row(&[(
            &format!("{}/{}", sound.group, sound.name),
            &format!("/station sound {}", key(&sound.group, &sound.name)),
        )]);
    }
    pages(&mut reply, "/station sounds", page, list.len());
    Ok(reply)
}

async fn journal(api: &ApiState, station: &StationSummary, args: &str) -> Result<Reply, String> {
    match args {
        "" => {
            let mut reply = Reply::new("Какой журнал посмотреть?");
            reply.row(&[
                ("Сервер Quasar", "/station logs server"),
                ("Система колонки", "/station logs system"),
            ]);
            reply.row(&[
                ("Ядро колонки", "/station logs dmesg"),
                ("Службы Quasar", "/station logs daemons"),
            ]);
            Ok(reply)
        }
        "server" => {
            let events = crate::logging::recent::headers(20);
            let mut lines = vec!["Журнал сервера · последние события (UTC)".to_owned()];
            if events.is_empty() {
                lines.push("Событий пока нет".into());
            }
            lines.extend(events.into_iter().map(|(at, level, target)| {
                format!("{} · {level} · {target}", at.get(11..19).unwrap_or(&at))
            }));
            Ok(Reply::new(lines.join("\n")))
        }
        _ => {
            let target = device_tools::station_target(api, station).await?;
            let (action, arg) = split(args);
            let mut source = action.to_owned();
            if matches!(action, "daemons" | "daemon") {
                let (_, info) = device_tools::collect_metrics(&target).await?;
                let list = info["logs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>();
                if action == "daemons" {
                    let page =
                        page_number(arg, list.len()).ok_or("Страница журналов недоступна")?;
                    let mut reply = Reply::new(if list.is_empty() {
                        "На этой прошивке нет доступных журналов Quasar"
                    } else {
                        "Выберите журнал службы"
                    });
                    for &file in list.iter().skip(page * PAGE).take(PAGE) {
                        reply.row(&[(file, &format!("/station logs daemon {}", key("log", file)))]);
                    }
                    pages(&mut reply, "/station logs daemons", page, list.len());
                    return Ok(reply);
                }
                source = list
                    .iter()
                    .find(|f| key("log", f) == arg)
                    .ok_or("Журнал больше не доступен")?
                    .to_string();
            } else if !matches!(args, "dmesg" | "system") {
                return Err("Выберите журнал в /station logs".into());
            }
            let bytes = device_tools::read_log(&target, &source, 200).await?;
            let text = String::from_utf8_lossy(&bytes);
            let mut counts = [0usize; 4];
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let line = line.to_lowercase();
                let bucket = if ["error", "failed", "panic", "fatal", "ошибк"]
                    .iter()
                    .any(|word| line.contains(word))
                {
                    0
                } else if ["warn", "timeout", "timed out", "предупрежд"]
                    .iter()
                    .any(|word| line.contains(word))
                {
                    1
                } else if ["connect", "disconnect", "handshake", "соединен"]
                    .iter()
                    .any(|word| line.contains(word))
                {
                    2
                } else {
                    3
                };
                counts[bucket] += 1;
            }
            let mut reply=Reply::new(format!("Журнал {} · сводка по последним {} строкам\nОшибки · {}\nПредупреждения · {}\nСоединения · {}\nПрочие · {}",source,counts.iter().sum::<usize>(),counts[0],counts[1],counts[2],counts[3]));
            reply.row(&[("‹ Журналы", "/station logs")]);
            Ok(reply)
        }
    }
}

async fn bluetooth(api: &ApiState, station: &StationSummary, args: &str) -> Result<Reply, String> {
    let (action, rest) = split(args);
    let target = device_tools::station_target(api, station).await?;
    let (state, page) = match action {
        "" | "list" => (device_tools::bluetooth_snapshot(&target).await?, rest),
        "connect" | "disconnect" | "scan" => (
            device_tools::bluetooth_session(&target, action, rest).await?,
            "",
        ),
        _ => return Err("Откройте Bluetooth в /station bt".into()),
    };
    if state["available"] != true {
        return Err(state["reason"]
            .as_str()
            .unwrap_or("Bluetooth недоступен")
            .into());
    }
    let devices = state["devices"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let page = page_number(page, devices.len()).ok_or("Страница устройств недоступна")?;
    let powered = state["powered"] == true;
    let mut reply = Reply::new(format!(
        "Bluetooth · {}
Устройства · {}",
        if powered {
            "включён"
        } else {
            "выключен"
        },
        devices.len()
    ));
    if powered {
        reply.row(&[("Искать устройства", "/station bt scan")]);
    }
    for device in devices.iter().skip(page * PAGE).take(PAGE) {
        let Some(mac) = device["mac"].as_str() else {
            continue;
        };
        let name = device["name"]
            .as_str()
            .unwrap_or(mac)
            .chars()
            .filter(|c| !c.is_control())
            .take(70)
            .collect::<String>();
        let connected = device["connected"] == true;
        let paired = device["paired"] == true;
        reply.text.push_str(&format!(
            "
{name} · {}",
            if connected {
                "подключено"
            } else if paired {
                "сопряжено"
            } else {
                "найдено"
            }
        ));
        if let Some(battery) = device["battery"].as_u64() {
            reply.text.push_str(&format!(" · {battery}%"));
        }
        if paired && powered {
            let (verb, label) = if connected {
                ("disconnect", "Отключить")
            } else {
                ("connect", "Подключить")
            };
            reply.row(&[(
                &format!("{label} · {name}"),
                &format!("/station bt {verb} {mac}"),
            )]);
        }
    }
    pages(&mut reply, "/station bt list", page, devices.len());
    Ok(reply)
}
