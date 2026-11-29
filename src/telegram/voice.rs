//! Private voice messages use local GigaAM and the same command dispatcher as buttons.
mod phrases;

use serde_json::Value;
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use super::{bot::Bot, commands::Reply};
use crate::{
    api::ApiState,
    audio::VoiceFormat,
    station_preferences::music_source::{self, MusicSource},
    stations::StationSummary,
};

const MAX_SECONDS: u32 = 90;

pub(super) async fn recognize(
    api: &ApiState,
    bot: &Bot,
    token: &str,
    voice: &Value,
) -> Result<String, String> {
    let context = api.runtime.snapshot();
    let giga = context
        .gigastt
        .as_ref()
        .ok_or("Локальное распознавание GigaAM выключено. Используйте кнопки пульта.")?;
    if voice["duration"]
        .as_u64()
        .is_some_and(|d| d > u64::from(MAX_SECONDS))
    {
        return Err("Для команды запишите голосовое до 90 секунд.".into());
    }
    let data = bot
        .file_bytes(
            token,
            voice,
            5 * 1024 * 1024,
            "Для команды запишите голосовое до 5 МБ.",
        )
        .await?;
    let format = if data.starts_with(b"OggS") {
        VoiceFormat::Ogg
    } else if data.get(4..8) == Some(b"ftyp") {
        VoiceFormat::M4a
    } else if data.starts_with(b"ID3")
        || (data.first() == Some(&0xff) && data.get(1).is_some_and(|b| b & 0xe0 == 0xe0))
    {
        VoiceFormat::Mp3
    } else {
        return Err("Не удалось прочитать голосовое. Запишите его микрофоном Telegram.".into());
    };
    let session = giga.start_with_format(format, Some(MAX_SECONDS));
    session.push_audio(&data);
    let transcript = session
        .finish(Duration::from_secs(35))
        .await
        .map_err(|_| "GigaAM не распознала запись. Попробуйте ещё раз.")?;
    let text = transcript.text.trim();
    if text.is_empty() {
        return Err("В записи не удалось разобрать слова.".into());
    }
    Ok(text.to_owned())
}

pub(super) struct Intent {
    pub station: String,
    pub action: Action,
}

pub(super) enum Action {
    Command(String),
    MusicChoice(String),
}

pub(super) async fn interpret(
    api: &ApiState,
    transcript: &str,
    stations: &[StationSummary],
    grants: &super::access::Grants,
    selected: Option<&str>,
) -> Result<Intent, String> {
    let normalized = phrases::normalize(transcript);
    let (station, text) = phrases::target(&normalized, stations, grants, selected)?;
    let action = match phrases::parse(text)? {
        phrases::Parsed::Command(cmd) => Action::Command(cmd),
        phrases::Parsed::Music(query) => {
            match music_source::explicit(&api.storage, &station.duid)
                .await
                .map_err(|_| "Не удалось прочитать источник музыки.")?
            {
                Some(MusicSource::Spotify) => {
                    Action::Command(format!("/music spotify findplay {query}"))
                }
                Some(MusicSource::Generated) => Action::Command(format!("/radio {query}")),
                Some(MusicSource::Ask) | None => Action::MusicChoice(query.to_owned()),
            }
        }
    };
    Ok(Intent {
        station: station.duid.clone(),
        action,
    })
}

struct Choice {
    token: uuid::Uuid,
    created: Instant,
    duid: String,
    query: String,
}

const CHOICE_TTL: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct Choices(Mutex<HashMap<i64, Choice>>);

impl Choices {
    pub fn offer(&self, chat: i64, duid: &str, query: &str) -> Reply {
        let mut choices = self.0.lock().unwrap();
        choices.retain(|_, item| item.created.elapsed() < CHOICE_TTL);
        let token = uuid::Uuid::new_v4();
        choices.insert(
            chat,
            Choice {
                token,
                created: Instant::now(),
                duid: duid.into(),
                query: query.into(),
            },
        );
        let mut r = Reply::new(format!("Где включить «{query}»?"));
        r.row(&[
            ("Spotify", &format!("/vsource {} sp", token.simple())),
            ("AI-радио", &format!("/vsource {} ai", token.simple())),
        ]);
        r
    }

    pub fn resolve(&self, chat: i64, args: &str) -> Result<(String, String), String> {
        let expired = "Выбор устарел. Отправьте голосовое ещё раз.";
        let (ticket, source) = args.split_once(' ').ok_or(expired)?;
        let ticket = uuid::Uuid::parse_str(ticket).map_err(|_| expired)?;
        let command = match source {
            "sp" => "/music spotify findplay",
            "ai" => "/radio",
            _ => return Err(expired.into()),
        };
        let mut choices = self.0.lock().unwrap();
        let item = choices
            .get(&chat)
            .filter(|c| c.token == ticket && c.created.elapsed() < CHOICE_TTL)
            .ok_or(expired)?;
        let intent = (item.duid.clone(), format!("{command} {}", item.query));
        choices.remove(&chat);
        Ok(intent)
    }

    pub fn clear(&self, chat: i64) {
        self.0.lock().unwrap().remove(&chat);
    }
    pub fn clear_all(&self) {
        self.0.lock().unwrap().clear();
    }
}
