//! Station-bound management API for the spoken audio library on the configured audio bridge.
use std::{sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    api::ApiState,
    auth::AuthManager,
    device_access::operations::{authorize, error},
};

pub fn router(auth: Arc<AuthManager>) -> Router<Arc<ApiState>> {
    Router::new()
        .route("/devices/{duid}/spoken", get(library).post(action))
        .route("/devices/{duid}/spoken-upload", post(upload))
        .layer(Extension(auth))
}

async fn library(
    State(state): State<Arc<ApiState>>,
    Extension(auth): Extension<Arc<AuthManager>>,
    Path(duid): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&state, &auth, &duid, &headers, false).await {
        return response;
    }
    response(command(&state, &duid, json!({"action":"spoken_library"})).await)
}

async fn action(
    State(state): State<Arc<ApiState>>,
    Extension(auth): Extension<Arc<AuthManager>>,
    Path(duid): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Err(response) = authorize(&state, &auth, &duid, &headers, true).await {
        return response;
    }
    response(command(&state, &duid, body).await)
}

#[derive(Deserialize)]
struct Upload {
    title: String,
}

async fn upload(
    State(state): State<Arc<ApiState>>,
    Extension(auth): Extension<Arc<AuthManager>>,
    Path(duid): Path<String>,
    Query(input): Query<Upload>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(response) = authorize(&state, &auth, &duid, &headers, true).await {
        return response;
    }
    let title = match upload_title(&input.title) {
        Ok(title) => title,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    if headers
        .get("content-length")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.parse::<u64>().ok())
        .is_some_and(|length| length > 512 * 1024 * 1024)
    {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "Аудиофайл больше 512 МиБ");
    }
    response(
        forward(
            &state,
            &duid,
            Some(title),
            reqwest::Body::wrap_stream(body.into_data_stream()),
        )
        .await,
    )
}

fn upload_title(title: &str) -> Result<&str, &'static str> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 240 {
        Err("Название аудиофайла должно содержать от 1 до 240 символов")
    } else {
        Ok(title)
    }
}

pub(crate) async fn import_book(
    state: &ApiState,
    duid: &str,
    name: &str,
    title: &str,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let title = if title.trim().is_empty() {
        std::path::Path::new(name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Аудиокнига")
    } else {
        title
    };
    let title = upload_title(title)?;
    forward(state, duid, Some(title), reqwest::Body::from(bytes))
        .await
        .map(|_| ())
        .map_err(|(_, message)| message)
}

type LibraryResult = Result<Value, (StatusCode, String)>;

fn response(result: LibraryResult) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err((status, message)) => error(status, &message),
    }
}

pub(crate) async fn command(state: &ApiState, duid: &str, body: Value) -> LibraryResult {
    forward(state, duid, None, reqwest::Body::from(body.to_string())).await
}

async fn forward(
    state: &ApiState,
    duid: &str,
    title: Option<&str>,
    body: reqwest::Body,
) -> LibraryResult {
    let ctx = state.runtime.snapshot();
    let remote = &ctx.remote;
    if !remote.owns("spoken_library") {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Для книг и подкастов подключите обновлённый аудиосервис".into(),
        ));
    }
    let path = if title.is_some() {
        "spoken_upload"
    } else {
        "spoken"
    };
    let Some(mut url) = remote.generated_library_url(duid, path) else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Аудиосервис не подключён".into(),
        ));
    };
    if let Some(title) = title {
        url.query_pairs_mut().append_pair("title", title);
    }
    let result = remote
        .audio_library_client()
        .post(url)
        .timeout(Duration::from_secs(if title.is_some() { 1800 } else { 45 }))
        .header(
            "content-type",
            if title.is_some() {
                "application/octet-stream"
            } else {
                "application/json"
            },
        )
        .body(body)
        .send()
        .await;
    let Ok(response) = result else {
        return Err((StatusCode::BAD_GATEWAY, "Аудиосервис не ответил".into()));
    };
    let status = response.status();
    match response.json::<Value>().await {
        Ok(value) if status.is_success() && value["duid"] == duid => Ok(value),
        Ok(value) if !status.is_success() => Err((
            status,
            value["detail"]
                .as_str()
                .unwrap_or("Аудиосервис отклонил запрос")
                .to_owned(),
        )),
        _ => Err((
            StatusCode::BAD_GATEWAY,
            "Некорректный ответ аудиосервиса".into(),
        )),
    }
}
