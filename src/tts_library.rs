//! Display names refer to voices registered on a particular Qwen Base server.
pub(crate) mod pronunciation;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    api::ApiState,
    auth::AuthManager,
    config::TtsProvider,
    openrouter::OpenRouter,
    server_settings::Patch,
};

const SAMPLE: &str = "Привет! Это мой голос. Сегодня хороший день, чтобы послушать музыку.";

#[derive(Default)]
pub struct RecentVoices(Mutex<VecDeque<(String, String)>>);

impl RecentVoices {
    pub fn remember(&self, id: &str, style: &str) {
        let mut recent = self.0.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|(name, _)| name != id);
        recent.push_front((id.to_owned(), style.to_owned()));
        recent.truncate(32);
    }

    fn entries(&self) -> VecDeque<(String, String)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub fn router(auth: Arc<AuthManager>) -> Router<Arc<ApiState>> {
    Router::new()
        .route("/settings/tts-library", get(list).post(action))
        .route("/settings/pronunciations", get(pronunciation::list).post(pronunciation::action))
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::from_fn_with_state(
            auth,
            crate::auth::require_settings_access,
        ))
}

#[derive(Serialize, Deserialize)]
struct SavedVoice {
    id: String,
    name: String,
    style: Option<String>,
}

pub(crate) fn namespace(url: &str) -> String {
    format!(
        "tts-library:{}:",
        hex::encode(Sha256::digest(url.as_bytes()))
    )
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn list(State(state): State<Arc<ApiState>>) -> Response {
    let settings = match state.settings.get().await {
        Ok(settings) => settings,
        Err(e) => return crate::server_settings_api::error(e),
    };
    let ctx = state.runtime.snapshot();
    let (Some(base), Some(url)) = (&ctx.local_tts, &ctx.config.local_tts_url) else {
        return Json(json!({"configured": false})).into_response();
    };
    let scope = namespace(url);
    let (voices, warning) = match catalog(&state.storage, &ctx, base, &scope).await {
        Ok(items) => items,
        Err((code, message)) => return error(code, message),
    };
    Json(json!({"configured":true, "scope":scope, "voices":voices, "warning":warning,
        "active":ctx.config.tts_provider == TtsProvider::Local, "default_voice":ctx.config.local_tts_voice,
        "revision":settings.revision})).into_response()
}

pub(crate) async fn catalog(
    storage: &crate::storage::Storage,
    ctx: &crate::uniproxy::UniproxyContext,
    base: &OpenRouter,
    scope: &str,
) -> Result<(Vec<serde_json::Value>, Option<&'static str>), (StatusCode, &'static str)> {
    let records = storage
        .list_control_values(scope, i64::MAX)
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Не удалось прочитать библиотеку голосов",
            )
        })?;
    let mut saved = BTreeMap::new();
    for record in records {
        let Ok(voice) = serde_json::from_value::<SavedVoice>(record) else {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Не удалось прочитать сохранённый голос",
            ));
        };
        saved.insert(voice.id.clone(), voice);
    }
    let result = base.voices().await;
    let warning = result
        .is_err()
        .then_some("Сервер озвучки не вернул список голосов. Проверьте подключение к Qwen3.");
    let mut ids = result.unwrap_or_default();
    ids.sort();
    ids.dedup();
    let recent = ctx.recent_voices.entries();
    let mut voices = Vec::new();
    for id in ids {
        let record = saved.remove(&id);
        let recent_style = recent.iter().position(|(name, _)| name == &id);
        let style = recent_style
            .map(|i| &recent[i].1)
            .or_else(|| record.as_ref().and_then(|v| v.style.as_ref()));
        voices.push(
            json!({"id":id, "name":record.as_ref().map(|v| &v.name), "style":style.cloned(),
                           "available":true, "recent":recent_style}),
        );
    }
    for (_, v) in saved {
        voices.push(
            json!({"id":v.id, "name":v.name, "style":v.style, "available":false, "recent":null}),
        );
    }
    Ok((voices, warning))
}

#[derive(Deserialize)]
struct Request {
    scope: String,
    id: String,
    #[serde(flatten)]
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Operation {
    Save { name: String },
    Remove,
    Preview,
    MakeDefault { revision: u64 },
}

async fn action(State(state): State<Arc<ApiState>>, Json(request): Json<Request>) -> Response {
    let ctx = state.runtime.snapshot();
    let (Some(base), Some(url)) = (&ctx.local_tts, &ctx.config.local_tts_url) else {
        return error(
            StatusCode::CONFLICT,
            "Настройте адрес локального сервера озвучки",
        );
    };
    let scope = namespace(url);
    if request.scope != scope {
        return error(
            StatusCode::CONFLICT,
            "Сервер озвучки изменился. Обновите библиотеку",
        );
    }
    let id = request.id;
    let key = format!("{scope}{id}");
    if !matches!(request.operation, Operation::Remove) {
        match base.voices().await {
            Ok(names) if !names.contains(&id) => {
                return error(StatusCode::CONFLICT, "Голоса больше нет на сервере озвучки")
            }
            Err(_) => return error(StatusCode::BAD_GATEWAY, "Сервер озвучки недоступен"),
            _ => {}
        }
    }
    match request.operation {
        Operation::Save { name } => {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 80 {
                return error(
                    StatusCode::BAD_REQUEST,
                    "Введите название от 1 до 80 символов",
                );
            }
            let mut style = ctx
                .recent_voices
                .entries()
                .into_iter()
                .find(|(voice, _)| voice == &id)
                .map(|(_, s)| s);
            if style.is_none() {
                match state.storage.get_control_value(&key).await {
                    Ok(Some(old)) => style = old["style"].as_str().map(str::to_owned),
                    Ok(None) => {}
                    Err(_) => {
                        return error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Не удалось прочитать сохранённый голос",
                        )
                    }
                }
            }
            let voice = json!({"id":id,"name":name,"style":style});
            match state.storage.set_control_value(&key, &voice).await {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(_) => error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Не удалось сохранить голос",
                ),
            }
        }
        Operation::Preview => match voice_sample(base, &ctx.config.local_tts_model, &id).await {
            Ok(audio) => {
                Json(json!({"audio":format!("data:audio/wav;base64,{}", STANDARD.encode(audio))}))
                    .into_response()
            }
            _ => error(
                StatusCode::BAD_GATEWAY,
                "Сервер озвучки не вернул звуковой пример",
            ),
        },
        Operation::MakeDefault { revision } => {
            if ctx.config.tts_provider != TtsProvider::Local {
                return error(
                    StatusCode::CONFLICT,
                    "Выберите локальный синтез в настройках сервера",
                );
            }
            let patch = Patch {
                revision,
                changes: BTreeMap::from([("LOCAL_TTS_VOICE".to_owned(), Some(id))]),
                mcp: None,
            };
            match state.settings.patch(patch).await {
                Ok(settings) => Json(json!({"revision":settings.revision})).into_response(),
                Err(e) => crate::server_settings_api::error(e),
            }
        }
        Operation::Remove => match state.storage.delete_control_value(&key).await {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(_) => error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Не удалось убрать голос из библиотеки",
            ),
        },
    }
}

pub(crate) async fn voice_sample(
    base: &OpenRouter,
    model: &str,
    id: &str,
) -> anyhow::Result<Vec<u8>> {
    preview(base, model, id, SAMPLE).await
}

async fn preview(base: &OpenRouter, model: &str, id: &str, text: &str) -> anyhow::Result<Vec<u8>> {
    let mut stream = base
        .local_speech(model, id, text)
        .await?;
    let mut pcm = Vec::new();
    while let Some(chunk) = stream.try_next().await? {
        anyhow::ensure!(
            pcm.len() + chunk.len() <= 24_000 * 2 * 60,
            "Preview too long"
        );
        pcm.extend_from_slice(&chunk);
    }
    anyhow::ensure!(!pcm.is_empty() && pcm.len() % 2 == 0, "Incomplete PCM");
    Ok(crate::audio::pcm_to_wav(&pcm, 24_000))
}
