//! Forward an explicit reply to a station over its existing uni.ws connection.
use super::{
    access::Grants,
    bot::Input,
    commands::{self, Reply},
    Controller, Settings,
};
use crate::{
    audio::{self, VoiceFormat},
    connections::{StationCommand, VoiceNote},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};

pub(super) const PROMPT: &str = "Голосовое для колонки «";
const MAX_SECONDS: u32 = 90;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Prompt {
    station: String,
    message: i64,
    expires: i64,
}

/// Consume the reply in the same database update that claims its Telegram update ID.
pub(super) fn claim(s: &mut Settings, input: &Input<'_>) -> Option<Prompt> {
    input.voice?;
    let id = input.reply_to?;
    if s.intercom.get(&input.chat)?.message == id {
        s.intercom.remove(&input.chat)
    } else {
        None
    }
}

pub(super) fn handles(s: &Settings, i: &Input<'_>, command: &str) -> bool {
    matches!(commands::split(command).0, "/intercom" | "/cancel")
        || i.voice.is_some() && (i.intercom_reply || s.intercom.contains_key(&i.chat))
}

pub(super) async fn handle(
    ctx: &Controller,
    s: &mut Settings,
    i: &Input<'_>,
    grants: &Grants,
    command: &str,
    claimed: Option<Prompt>,
) -> Result<Option<Reply>, String> {
    let (cmd, args) = commands::split(command);
    if (cmd == "/cancel" || args == "cancel") && i.voice.is_none() {
        s.intercom.remove(&i.chat);
        return Ok(Some(Reply::new("Передача голосового отменена.")));
    }
    if !grants.command("/intercom", "") {
        return Err("Владелец ограничил передачу голосовых.".into());
    }
    if let Some(file) = i.voice {
        let expired = "Приглашение устарело. Начните новую передачу через /intercom.";
        let prompt = claimed
            .as_ref()
            .or_else(|| s.intercom.get(&i.chat))
            .ok_or(expired)?;
        if prompt.expires <= Utc::now().timestamp() {
            s.intercom.remove(&i.chat);
            return Err(expired.into());
        }
        if i.reply_to != Some(prompt.message) {
            return Err(if i.intercom_reply {
                expired
            } else {
                "Ответьте голосовым на приглашение с названием колонки или отправьте /cancel."
            }
            .into());
        }
        if !grants.station(&prompt.station) {
            return Err("Колонка недоступна.".into());
        }
        let connection = ctx
            .api
            .registry
            .current_connection_id(&prompt.station)
            .ok_or("Колонка отключена.")?;
        if file["duration"]
            .as_u64()
            .is_some_and(|seconds| seconds > u64::from(MAX_SECONDS))
        {
            return Err(
                "Запишите голосовое до 90 секунд. Начните новую передачу через /intercom.".into(),
            );
        }
        let data = ctx
            .bot
            .file_bytes(
                &s.token,
                file,
                5 * 1024 * 1024,
                "Запишите голосовое до 5 МБ и начните новую передачу через /intercom.",
            )
            .await?;
        let format = VoiceFormat::detect(&data)
            .ok_or("Не удалось прочитать запись. Отправьте голосовое из Telegram.")?;
        let audio = audio::voice_for_station(&data, format, MAX_SECONDS)
            .await
            .map_err(|_| "Не удалось подготовить запись для колонки.")?;
        if !grants.current() || prompt.expires <= Utc::now().timestamp() {
            return Err(expired.into());
        }
        let note = Arc::new(VoiceNote {
            audio,
            delivered: Default::default(),
            expires_at: grants.expires_at,
        });
        if !ctx.api.registry.send_to_current(
            &prompt.station,
            connection,
            StationCommand::VoiceNote(Arc::downgrade(&note)),
        ) {
            return Err("Соединение с колонкой прервалось.".into());
        }
        tokio::time::timeout(Duration::from_secs(10), note.delivered.notified())
            .await
            .map_err(|_| {
                "Колонка не подтвердила приём записи. Откройте /intercom и попробуйте снова."
            })?;
        return Ok(Some(Reply::new("Голосовая запись передана колонке.")));
    }
    s.intercom.remove(&i.chat);
    let mut stations = ctx
        .api
        .storage
        .list()
        .await
        .map_err(|_| "Список колонок недоступен.")?;
    stations.retain(|station| grants.station(&station.duid));
    stations.sort_by(|a, b| a.name.cmp(&b.name).then(a.duid.cmp(&b.duid)));
    let (op, key) = commands::split(args);
    if op == "page" || args.is_empty() && stations.len() != 1 {
        if stations.is_empty() {
            return Err("Нет доступных колонок.".into());
        }
        let page =
            commands::page_number(key, stations.len()).ok_or("Выберите страницу из списка.")?;
        let mut reply = Reply::new("Куда передать голосовое?");
        for station in stations
            .iter()
            .skip(page * commands::PAGE)
            .take(commands::PAGE)
        {
            let key = commands::station_key(station);
            let state = if ctx.api.registry.is_connected(&station.duid) {
                ""
            } else {
                " · офлайн"
            };
            reply.keyboard.push(vec![(
                format!("{}{state}", station.name),
                format!("/intercom to {key}"),
            )]);
        }
        commands::pages(&mut reply, "/intercom page", page, stations.len());
        reply.row(&[("Отмена", "/intercom cancel")]);
        return Ok(Some(reply));
    }
    let station = if args.is_empty() {
        stations.first()
    } else if op == "to" {
        stations
            .iter()
            .find(|station| commands::station_key(station) == key)
    } else {
        None
    }
    .ok_or("Выберите колонку через /intercom.")?;
    if !ctx.api.registry.is_connected(&station.duid) {
        return Err(format!("«{}» сейчас офлайн.", station.name));
    }
    let text = format!(
        "{PROMPT}{}». Ответьте на это сообщение голосовым до 90 секунд. Приглашение действует 5 минут. Отмена — /cancel.",
        station.name
    );
    let message = ctx
        .bot
        .prompt_voice(&s.token, i.chat, &text)
        .await
        .map_err(|err| err.message)?;
    let now = Utc::now().timestamp();
    s.intercom.retain(|_, prompt| prompt.expires > now);
    s.intercom.insert(
        i.chat,
        Prompt {
            station: station.duid.clone(),
            message,
            expires: now + 300,
        },
    );
    Ok(None)
}
