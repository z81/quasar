use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{ops, Context};
use crate::storage::Storage;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MusicSource {
    #[default]
    Spotify,
    Generated,
    Ask,
}

impl MusicSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Spotify => "spotify",
            Self::Generated => "generated",
            Self::Ask => "ask",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preference {
    source: MusicSource,
}

fn key(duid: &str) -> String {
    format!("music-source:{duid}")
}

pub(crate) async fn load(storage: &Storage, duid: &str) -> anyhow::Result<MusicSource> {
    Ok(explicit(storage, duid).await?.unwrap_or_default())
}

pub(crate) async fn explicit(storage: &Storage, duid: &str) -> anyhow::Result<Option<MusicSource>> {
    let value = storage.get_control_value(&key(duid)).await?;
    Ok(value.map(serde_json::from_value).transpose()?)
}

pub(super) async fn read(
    State(context): State<Arc<Context>>,
    Path(duid): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = ops::authorize(&context.api, &context.auth, &duid, &headers, false).await
    {
        return response;
    }
    match load(&context.api.storage, &duid).await {
        Ok(source) => Json(Preference { source }).into_response(),
        Err(_) => ops::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Не удалось прочитать источник музыки",
        ),
    }
}

pub(super) async fn update(
    State(context): State<Arc<Context>>,
    Path(duid): Path<String>,
    headers: HeaderMap,
    Json(preference): Json<Preference>,
) -> Response {
    if let Err(response) = ops::authorize(&context.api, &context.auth, &duid, &headers, true).await
    {
        return response;
    }
    match context
        .api
        .storage
        .set_control_value(&key(&duid), &json!(preference.source))
        .await
    {
        Ok(()) => Json(preference).into_response(),
        Err(_) => ops::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Не удалось сохранить источник музыки",
        ),
    }
}
