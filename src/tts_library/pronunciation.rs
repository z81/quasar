use std::{collections::BTreeMap, sync::Arc};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;
use unicode_segmentation::UnicodeSegmentation;

use super::error;
use crate::{api::ApiState, storage::Storage};

const KEY: &str = "tts-pronunciations:v1";
type Entries = BTreeMap<String, String>;

pub(crate) struct Dictionary {
    storage: Arc<Storage>,
    entries: RwLock<Entries>,
}

impl Dictionary {
    pub(crate) async fn load(storage: Arc<Storage>) -> anyhow::Result<Arc<Self>> {
        let entries = storage
            .get_control_value(KEY)
            .await?
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        Ok(Arc::new(Self {
            storage,
            entries: RwLock::new(entries),
        }))
    }

    pub(crate) async fn pronounce(&self, text: String) -> String {
        let entries = self.entries.read().await;
        if entries.is_empty() {
            text
        } else {
            substitute(&text, &entries)
        }
    }
}

fn substitute(text: &str, entries: &Entries) -> String {
    let mut spoken = String::with_capacity(text.len());
    for part in text.split_word_bounds() {
        spoken.push_str(
            entries
                .get(&part.to_lowercase())
                .map(String::as_str)
                .unwrap_or(part),
        );
    }
    spoken
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Operation {
    Save {
        word: String,
        reading: String,
    },
    Remove {
        word: String,
    },
    Preview {
        word: String,
        reading: String,
        text: String,
    },
}

pub(super) async fn list(State(state): State<Arc<ApiState>>) -> Response {
    let ctx = state.runtime.snapshot();
    let entries = ctx.pronunciations.entries.read().await;
    Json(json!({"entries": &*entries, "preview": ctx.local_tts.is_some()})).into_response()
}

pub(super) async fn action(
    State(state): State<Arc<ApiState>>,
    Json(input): Json<Operation>,
) -> Response {
    let (word, reading, example) = match input {
        Operation::Save { word, reading } => (word, Some(reading), None),
        Operation::Remove { word } => (word, None, None),
        Operation::Preview {
            word,
            reading,
            text,
        } => (word, Some(reading), Some(text)),
    };
    let word = word.trim().to_lowercase();
    if word.is_empty() || word.chars().count() > 80 || !word.unicode_words().eq([word.as_str()]) {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Введите одно слово длиной до 80 символов",
        );
    }
    let reading = reading.as_deref().map(str::trim);
    if reading
        .is_some_and(|v| v.is_empty() || v.chars().count() > 160 || v.chars().any(char::is_control))
    {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Введите произношение одной строкой до 160 символов",
        );
    }
    let ctx = state.runtime.snapshot();
    let dictionary = &ctx.pronunciations;
    if let Some(text) = example {
        if text.trim().is_empty()
            || text.chars().count() > 400
            || !text.unicode_words().any(|w| w.to_lowercase() == word)
        {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Введите фразу с выбранным словом длиной до 400 символов",
            );
        }
        let Some(base) = ctx.local_tts.as_ref() else {
            return error(
                StatusCode::CONFLICT,
                "Укажите адрес локального синтеза в настройках озвучки",
            );
        };
        let mut entries = dictionary.entries.read().await.clone();
        if let Some(reading) = reading {
            entries.insert(word, reading.into());
        }
        let spoken = substitute(&text, &entries);
        return match super::preview(
            base,
            &ctx.config.local_tts_model,
            &ctx.config.local_tts_voice,
            &spoken,
        )
        .await
        {
            Ok(audio) => {
                Json(json!({"audio":format!("data:audio/wav;base64,{}",STANDARD.encode(audio))}))
                    .into_response()
            }
            Err(_) => error(
                StatusCode::BAD_GATEWAY,
                "Локальный синтезатор не вернул звуковой пример",
            ),
        };
    }
    let mut entries = dictionary.entries.write().await;
    let mut next = entries.clone();
    if let Some(reading) = reading {
        if next.len() >= 512 && !next.contains_key(&word) {
            return error(StatusCode::CONFLICT, "В словаре уже 512 слов");
        }
        next.insert(word, reading.to_string());
    } else {
        next.remove(&word);
    }
    if dictionary
        .storage
        .set_control_value(KEY, &json!(&next))
        .await
        .is_err()
    {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Не удалось сохранить словарь",
        );
    }
    *entries = next;
    Json(json!({"entries": &*entries, "preview": ctx.local_tts.is_some()})).into_response()
}
