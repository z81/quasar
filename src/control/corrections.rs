//! Station-specific literal corrections applied after speech recognition, before command routing.
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock},
};

use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, put},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;
use unicode_segmentation::UnicodeSegmentation;

use super::{unavailable, Control};
use crate::{auth::AuthManager, storage::Storage};

const PREFIX: &str = "asr-dictionary:";
const MAX_WORDS: usize = 8;
type Rules = BTreeMap<String, String>;

#[derive(Deserialize, Serialize)]
struct StationRules {
    duid: String,
    entries: Rules,
}

pub(super) struct Dictionary {
    stations: RwLock<HashMap<String, Rules>>,
    edits: Mutex<()>,
}

impl Dictionary {
    pub(super) async fn load(storage: &Storage) -> anyhow::Result<Self> {
        let mut stations = HashMap::new();
        for value in storage.list_control_values(PREFIX, i64::MAX).await? {
            let saved: StationRules = serde_json::from_value(value)?;
            stations.insert(saved.duid, saved.entries);
        }
        Ok(Self {
            stations: RwLock::new(stations),
            edits: Mutex::new(()),
        })
    }

    fn rules(&self, duid: &str) -> Rules {
        self.stations
            .read()
            .unwrap()
            .get(duid)
            .cloned()
            .unwrap_or_default()
    }
}

impl Control {
    pub(crate) fn correct_asr<'a>(&self, duid: &str, raw: &'a str) -> Cow<'a, str> {
        let stations = self.corrections.stations.read().unwrap();
        match stations.get(duid) {
            Some(entries) if !entries.is_empty() => substitute(raw, entries),
            _ => Cow::Borrowed(raw),
        }
    }
}

/// Match whole words, longest phrase first. Preserve punctuation and spacing outside the match.
/// Replacements cannot trigger another rule or cross punctuation between two words.
fn substitute<'a>(text: &'a str, entries: &Rules) -> Cow<'a, str> {
    let words: Vec<_> = text.unicode_word_indices().collect();
    let mut copy_from = 0;
    let mut result = String::new();
    let mut i = 0;
    while i < words.len() {
        let start = words[i].0;
        let mut end = start;
        let mut key = String::new();
        let mut matched = None;
        for (j, &(offset, word)) in words.iter().enumerate().skip(i).take(MAX_WORDS) {
            if j != i {
                let separator = &text[end..offset];
                if separator.is_empty() || !separator.chars().all(char::is_whitespace) {
                    break;
                }
                key.push(' ');
            }
            key.push_str(&word.to_lowercase());
            end = offset + word.len();
            if let Some(value) = entries.get(&key) {
                matched = Some((j + 1, end, value));
            }
        }
        if let Some((next, end, value)) = matched {
            result.push_str(&text[copy_from..start]);
            result.push_str(value);
            i = next;
            copy_from = end;
        } else {
            i += 1;
        }
    }
    if copy_from == 0 {
        Cow::Borrowed(text)
    } else {
        result.push_str(&text[copy_from..]);
        Cow::Owned(result)
    }
}

pub(super) fn router(auth: Arc<AuthManager>) -> Router<Arc<Control>> {
    Router::new()
        .route("/control/history/{id}/correction", put(correct))
        .route(
            "/devices/{duid}/recognition-rules",
            get(list).delete(remove),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
        .layer(axum::middleware::from_fn_with_state(
            auth,
            crate::auth::require_settings_access,
        ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    heard: String,
    replacement: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    expected: String,
    text: String,
    rule: Option<Rule>,
}

fn invalid(message: &'static str) -> Response {
    (StatusCode::UNPROCESSABLE_ENTITY, message).into_response()
}

async fn correct(
    State(control): State<Arc<Control>>,
    Path(id): Path<String>,
    Json(edit): Json<Edit>,
) -> Response {
    let text = edit.text.trim();
    if text.is_empty() || text.chars().count() > 4000 || text.chars().any(char::is_control) {
        return invalid("Введите реплику одной строкой до 4000 символов.");
    }
    let _edit = control.corrections.edits.lock().await;
    let mut records = control.records.lock().await;
    let Some(record) = records.get(&id) else {
        return (StatusCode::NOT_FOUND, "Реплика удалена из истории.").into_response();
    };
    if record.label != "Голос"
        || record.body["eventText"]
            .as_str()
            .is_none_or(|t| t.is_empty())
    {
        return invalid("Исправить можно только распознанную голосовую реплику.");
    }
    if edit.expected != record.text && text != record.text {
        return (
            StatusCode::CONFLICT,
            "Реплика уже изменена. Откройте редактор заново.",
        )
            .into_response();
    }
    let mut next = record.clone();
    let original = next
        .recognized_text
        .get_or_insert_with(|| record.text.clone());
    next.text = text.into();
    next.body["eventText"] = json!(text);
    let record_key = format!("command:{id}");
    if let Some(rule) = edit.rule {
        let heard = rule
            .heard
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        let replacement = rule.replacement.trim();
        if heard.is_empty()
            || heard.chars().count() > 100
            || heard.split(' ').count() > MAX_WORDS
            || !heard.split(' ').all(|w| w.unicode_words().eq([w]))
        {
            return invalid("Укажите от одного до восьми целых слов из распознанной фразы.");
        }
        if replacement.is_empty()
            || replacement.chars().count() > 120
            || replacement.chars().any(char::is_control)
            || !text.to_lowercase().contains(&replacement.to_lowercase())
        {
            return invalid(
                "Укажите правильный вариант из исправленной фразы длиной до 120 символов.",
            );
        }
        let one = Rules::from([(heard.clone(), replacement.to_string())]);
        if !matches!(substitute(original, &one), Cow::Owned(_)) {
            return invalid("Ослышка должна встречаться в исходной реплике целиком.");
        }
        let mut saved = StationRules {
            duid: record.duid.clone(),
            entries: control.corrections.rules(&record.duid),
        };
        if saved.entries.len() >= 256 && !saved.entries.contains_key(&heard) {
            return (
                StatusCode::CONFLICT,
                "У колонки уже 256 замен. Удалите ненужную в истории.",
            )
                .into_response();
        }
        saved.entries.insert(heard, replacement.into());
        if control
            .storage
            .set_control_pair(
                (&record_key, &json!(&next)),
                (&format!("{PREFIX}{}", record.duid), &json!(&saved)),
            )
            .await
            .is_err()
        {
            return unavailable();
        }
        control
            .corrections
            .stations
            .write()
            .unwrap()
            .insert(saved.duid, saved.entries);
    } else if control
        .storage
        .set_control_value(&record_key, &json!(&next))
        .await
        .is_err()
    {
        return unavailable();
    }
    let response = Json(&next).into_response();
    records.insert(id, next);
    response
}

async fn list(State(control): State<Arc<Control>>, Path(duid): Path<String>) -> Json<Rules> {
    Json(control.corrections.rules(&duid))
}

#[derive(Deserialize)]
struct Remove {
    heard: String,
}

async fn remove(
    State(control): State<Arc<Control>>,
    Path(duid): Path<String>,
    Json(input): Json<Remove>,
) -> Response {
    let _edit = control.corrections.edits.lock().await;
    let mut saved = StationRules {
        entries: control.corrections.rules(&duid),
        duid,
    };
    if saved.entries.remove(&input.heard).is_some() {
        if control
            .storage
            .set_control_value(&format!("{PREFIX}{}", saved.duid), &json!(&saved))
            .await
            .is_err()
        {
            return unavailable();
        }
        control
            .corrections
            .stations
            .write()
            .unwrap()
            .insert(saved.duid, saved.entries.clone());
    }
    Json(saved.entries).into_response()
}
