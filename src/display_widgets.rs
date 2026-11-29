//! Owner-configured overlays for the Midi clock. The firmware owns the display between overlays.
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use crate::{
    api::ApiState,
    auth::AuthManager,
    device_access::{display, operations as ops},
    mcp::Mcp,
    storage::Storage,
};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Mutex;

const PREFIX: &str = "display-widget:v1:";

#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Config {
    timer: bool,
    sensor: Option<Sensor>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Sensor {
    source: String,
    entity: String,
    phrase: String,
    interval_minutes: u16,
}

#[derive(Clone, Default)]
pub(crate) struct Entry {
    config: Config,
    render: Arc<Mutex<()>>,
    next_sensor: Option<Instant>,
}

#[derive(Clone, Default)]
pub(crate) struct Registry {
    entries: Arc<RwLock<HashMap<String, Entry>>>,
    edits: Arc<Mutex<()>>,
}

fn phrase(value: &str) -> String {
    value
        .trim()
        .trim_end_matches(['.', '!', '?'])
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Registry {
    pub async fn load(&self, storage: &Storage) -> anyhow::Result<()> {
        for row in storage.list_control_values(PREFIX, i64::MAX).await? {
            if let Some(id) = row["duid"].as_str() {
                match serde_json::from_value(row["config"].clone()) {
                    Ok(config) => self.set(id, config),
                    Err(error) => {
                        tracing::warn!(%error, "Skipping invalid display widget configuration")
                    }
                }
            }
        }
        Ok(())
    }
    fn set(&self, id: &str, config: Config) {
        let mut entries = self.entries.write().unwrap();
        if config == Config::default() {
            entries.remove(id);
        } else {
            let entry = entries.entry(id.to_owned()).or_default();
            entry.config = config;
            entry.next_sensor = None;
        }
    }
    fn get(&self, id: &str) -> Entry {
        self.entries
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }
    pub(crate) fn sensor_label(&self, id: &str) -> Option<String> {
        self.get(id).config.sensor.map(|sensor| sensor.phrase)
    }

    pub fn for_phrase(&self, id: &str, spoken: &str) -> Option<Entry> {
        let entries = self.entries.read().unwrap();
        let entry = entries.get(id)?;
        let alias = &entry.config.sensor.as_ref()?.phrase;
        let spoken = phrase(spoken);
        (spoken == *alias || spoken.strip_prefix("покажи ") == Some(alias.as_str()))
            .then(|| entry.clone())
    }
}

struct Context {
    api: Arc<ApiState>,
    auth: Arc<AuthManager>,
}

pub fn router(api: Arc<ApiState>, auth: Arc<AuthManager>) -> Router {
    tokio::spawn(background(Arc::downgrade(&api)));
    Router::new()
        .route(
            "/devices/{duid}/display-widgets",
            get(read).put(save).post(show),
        )
        .with_state(Arc::new(Context { api, auth }))
}

async fn read(
    State(ctx): State<Arc<Context>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = ops::authorize(&ctx.api, &ctx.auth, &id, &headers, false).await {
        return r;
    }
    Json(ctx.api.registry.widgets.get(&id).config).into_response()
}

async fn save(
    State(ctx): State<Arc<Context>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut config): Json<Config>,
) -> Response {
    match ops::authorized_station(&ctx.api, &ctx.auth, &id, &headers, true).await {
        Err(response) => return response,
        Ok(station) if station.platform != "cucumber" && config != Config::default() => {
            return ops::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Виджеты поддерживает Станция Миди",
            );
        }
        Ok(_) => {}
    }
    let registry = &ctx.api.registry.widgets;
    let _edit = registry.edits.lock().await;
    if let Some(sensor) = &mut config.sensor {
        sensor.phrase = phrase(&sensor.phrase);
        if sensor.source.is_empty()
            || sensor.source.len() > 128
            || sensor.entity.len() > 256
            || sensor.phrase.is_empty()
            || sensor.phrase.chars().count() > 60
            || !matches!(sensor.interval_minutes, 0 | 1 | 5 | 15 | 30 | 60)
        {
            return ops::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Выберите датчик, голосовую фразу и интервал",
            );
        }
        let existing = registry.get(&id).config.sensor;
        if existing
            .as_ref()
            .is_none_or(|old| old.source != sensor.source || old.entity != sensor.entity)
        {
            if let Err(message) = reading(&ctx.api.runtime.snapshot().mcp, sensor).await {
                return ops::error(StatusCode::UNPROCESSABLE_ENTITY, message);
            }
        }
    }
    let key = format!("{PREFIX}{id}");
    let stored = if config == Config::default() {
        ctx.api.storage.delete_control_value(&key).await
    } else {
        ctx.api
            .storage
            .set_control_value(&key, &json!({"duid":id,"config":config}))
            .await
    };
    if stored.is_err() {
        return ops::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Не удалось сохранить виджеты",
        );
    }
    registry.set(&id, config.clone());
    Json(config).into_response()
}

async fn show(
    State(ctx): State<Arc<Context>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = ops::authorize(&ctx.api, &ctx.auth, &id, &headers, true).await {
        return r;
    }
    match show_selected(&ctx.api, &id).await {
        Ok(value) => Json(json!({"value":value})).into_response(),
        Err(error) => ops::error(StatusCode::CONFLICT, error),
    }
}

pub(crate) async fn show_selected(api: &ApiState, id: &str) -> Result<String, String> {
    let entry = api.registry.widgets.get(id);
    show_sensor(&api.storage, &api.runtime.snapshot().mcp, id, &entry).await
}

async fn reading(mcp: &Mcp, sensor: &Sensor) -> Result<(String, bool), String> {
    let snapshots = mcp.dashboard().await;
    let data = snapshots
        .iter()
        .find(|s| !s.stale && s.error.is_none() && s.source == sensor.source)
        .ok_or("Home Assistant не прислал свежие показания")?;
    let entity = data
        .devices
        .iter()
        .flat_map(|d| &d.entities)
        .find(|e| e.id == sensor.entity)
        .ok_or("Датчик не доступен этой колонке")?;
    let value = match entity.state.as_str() {
        "on" => "ON".to_owned(),
        "off" => "OFF".to_owned(),
        v => {
            let n = v
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && (-999.49..=9999.49).contains(n))
                .ok_or(
                    "Для дисплея нужно числовое показание до четырёх цифр или состояние on/off",
                )?;
            let decimal = format!("{n:.1}");
            if decimal.ends_with(".0") || decimal.len() > 5 {
                format!("{n:.0}")
            } else {
                decimal
            }
        }
    };
    Ok((value, matches!(entity.unit.as_deref(), Some("°C" | "°F"))))
}

pub(crate) async fn show_sensor(
    storage: &Storage,
    mcp: &Mcp,
    id: &str,
    entry: &Entry,
) -> Result<String, String> {
    let sensor = entry
        .config
        .sensor
        .as_ref()
        .ok_or("Сначала выберите датчик")?;
    let _guard = entry.render.lock().await;
    let (value, degree) = reading(mcp, sensor).await?;
    let script = display::widget_script(&[(value.clone(), false)], false, degree)?;
    render(storage, id, &script).await?;
    Ok(value)
}

async fn render(storage: &Storage, id: &str, script: &str) -> Result<(), String> {
    let stations = storage.list().await.map_err(|_| "Хранилище недоступно")?;
    let station = stations
        .iter()
        .find(|s| s.duid == id && s.platform == "cucumber")
        .ok_or("Виджеты поддерживает Станция Миди")?;
    let target = ops::resolve_station(station, None).map_err(|_| "Адрес ADB колонки недоступен")?;
    let _guard = ops::exclusive(&target).await?;
    let (code, output) = ops::execute(&target, script).await?;
    match (code, output.trim_ascii()) {
        (0, b"completed") => Ok(()),
        (0, _) | (3 | 4, _) => Err("Дисплей занят другой анимацией".into()),
        _ => Err("Колонка не подтвердила вывод на дисплей".into()),
    }
}

async fn background(api: std::sync::Weak<ApiState>) {
    use futures_util::{stream, StreamExt};
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let Some(api) = api.upgrade() else { return };
        let entries = api.registry.widgets.entries.read().unwrap().clone();
        stream::iter(entries)
            .for_each_concurrent(4, |(id, entry)| {
                let api = api.clone();
                async move {
                    if !api.registry.is_connected(&id) {
                        return;
                    }
                    let Ok(_guard) = entry.render.try_lock() else {
                        return;
                    };
                    if entry.config.timer {
                        if let Ok(timers) = api.schedules.list_timers(&id).await {
                            if let Some(seconds) = timers
                                .iter()
                                .filter(|t| t.enabled && t.status == "scheduled")
                                .filter_map(|t| {
                                    chrono::DateTime::parse_from_rfc3339(t.next_run_at.as_deref()?)
                                        .ok()
                                })
                                .map(|at| {
                                    (at.signed_duration_since(Utc::now()).num_milliseconds() + 999)
                                        / 1000
                                })
                                .filter(|v| *v > 0)
                                .min()
                            {
                                let values = (0..seconds.min(5))
                                    .map(|i| {
                                        let s = seconds - i;
                                        if s >= 360000 {
                                            (format!("{}H", s / 3600), false)
                                        } else if s >= 3600 {
                                            (format!("{:02}{:02}", s / 3600, s / 60 % 60), true)
                                        } else {
                                            (format!("{:02}{:02}", s / 60, s % 60), true)
                                        }
                                    })
                                    .collect::<Vec<_>>();
                                if let Ok(script) = display::widget_script(&values, true, false) {
                                    let _ = render(&api.storage, &id, &script).await;
                                }
                                return;
                            }
                        }
                    }
                    let Some(sensor) = entry.config.sensor.filter(|s| s.interval_minutes > 0)
                    else {
                        return;
                    };
                    let now = Instant::now();
                    if entry.next_sensor.is_some_and(|at| at > now) {
                        return;
                    }
                    if let Some(current) =
                        api.registry.widgets.entries.write().unwrap().get_mut(&id)
                    {
                        current.next_sensor = Some(
                            now + Duration::from_secs(60 * u64::from(sensor.interval_minutes)),
                        );
                    }
                    if let Ok((value, degree)) = reading(&api.runtime.snapshot().mcp, &sensor).await
                    {
                        if let Ok(script) = display::widget_script(&[(value, false)], false, degree)
                        {
                            let _ = render(&api.storage, &id, &script).await;
                        }
                    }
                }
            })
            .await;
    }
}
