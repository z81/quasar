//! One music sleep timer per station. The playback deadline belongs to the
//! server so closing the player, a new dialog or a page reload cannot cancel it.

use std::collections::HashMap;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use anyhow::{anyhow, ensure, Result};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::{
    agent::{FunctionDefinition, FunctionKind},
    api::ApiState,
    connections::{ConnectionRegistry, StationCommand},
    player,
    runtime::Runtime,
    storage::Storage,
};

const PREFIX: &str = "music-sleep:";
const DAY: u32 = 86_400;
const DEFAULT_FADE: u32 = 30;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Timer {
    duid: String,
    ends_at_ms: i64,
    fade_seconds: u32,
    original_volume: Option<u8>,
    last_volume: Option<u8>,
    #[serde(skip)]
    observed_volume: Option<u8>,
    #[serde(skip)]
    requested_state: bool,
    error: Option<String>,
}

impl Timer {
    fn status(&self) -> Value {
        json!({"ends_at_ms": self.ends_at_ms,
               "remaining_ms": (self.ends_at_ms - Utc::now().timestamp_millis()).max(0),
               "fade_seconds": self.fade_seconds, "error": self.error})
    }

    // Station reports can lag and can be rounded to its native ten-step scale.
    // A change outside the fade trajectory belongs to the user.
    fn manual_volume(&self, current: Option<u8>) -> bool {
        let (Some(current), Some(last), Some(previous)) = (
            current,
            self.last_volume,
            self.observed_volume.or(self.original_volume),
        ) else {
            return false;
        };
        current != previous && (current > previous || current.saturating_add(9) < last)
    }

    fn restore(&self, registry: &ConnectionRegistry) -> Option<u8> {
        let original = self.original_volume?;
        if self.last_volume.is_some()
            && !self.manual_volume(registry.player.volume(&self.duid))
            && player::set_station_volume(registry, &self.duid, original)
        {
            Some(original)
        } else {
            None
        }
    }
}

type StationTimer = Arc<Mutex<Option<Timer>>>;

pub struct SleepTimers {
    storage: Arc<Storage>,
    stations: RwLock<HashMap<String, StationTimer>>,
}

impl SleepTimers {
    pub async fn load(storage: Arc<Storage>) -> Result<Arc<Self>> {
        let mut stations = HashMap::new();
        for value in storage.list_control_values(PREFIX, i64::MAX).await? {
            let timer: Timer = serde_json::from_value(value)?;
            stations.insert(timer.duid.clone(), Arc::new(Mutex::new(Some(timer))));
        }
        Ok(Arc::new(Self {
            storage,
            stations: RwLock::new(stations),
        }))
    }

    fn station(&self, duid: &str) -> Option<StationTimer> {
        self.stations.read().unwrap().get(duid).cloned()
    }

    async fn save(&self, duid: &str, timer: Option<&Timer>) -> Result<()> {
        let key = format!("{PREFIX}{duid}");
        match timer {
            Some(timer) => {
                self.storage
                    .set_control_value(&key, &serde_json::to_value(timer)?)
                    .await
            }
            None => self.storage.delete_control_value(&key).await,
        }
    }

    pub async fn status(&self, duid: &str) -> Option<Value> {
        self.station(duid)?.lock().await.as_ref().map(Timer::status)
    }

    pub async fn cancel_for_alarm(&self, registry: &ConnectionRegistry, duid: &str) -> Option<u8> {
        let station = self.station(duid)?;
        let mut slot = station.lock().await;
        let timer = slot.as_ref()?;
        if timer.error.is_some() {
            return None;
        }
        if let Err(error) = self.save(duid, None).await {
            tracing::warn!("could not cancel music sleep timer for alarm: {error}");
        }
        let restored = timer.restore(registry);
        *slot = None;
        restored
    }

    /// A manual change during fade owns the volume from now on. The requested
    /// stop deadline still applies to whichever source is playing on the station.
    pub async fn yield_volume(&self, duid: &str) -> Result<()> {
        if let Some(station) = self.station(duid) {
            let mut slot = station.lock().await;
            if let Some(timer) = slot.as_mut().filter(|t| t.original_volume.is_some()) {
                let mut changed = timer.clone();
                changed.fade_seconds = 0;
                changed.original_volume = None;
                changed.last_volume = None;
                self.save(duid, Some(&changed)).await?;
                *timer = changed;
            }
        }
        Ok(())
    }

    pub async fn command(
        &self,
        registry: &ConnectionRegistry,
        duid: &str,
        input: Command,
    ) -> Result<Value> {
        let next = match input {
            Command::Status => return Ok(json!({"timer":self.status(duid).await})),
            Command::Set {
                duration_seconds,
                fade_seconds,
            } => {
                ensure!(registry.is_connected(duid), "Колонка не подключена");
                ensure!(
                    (1..=DAY).contains(&duration_seconds),
                    "Укажите длительность от секунды до суток"
                );
                let fade = fade_seconds.unwrap_or(DEFAULT_FADE.min(duration_seconds));
                ensure!(
                    fade <= duration_seconds,
                    "Затухание не может длиться дольше таймера"
                );
                Some(Timer {
                    duid: duid.to_owned(),
                    ends_at_ms: Utc::now().timestamp_millis() + i64::from(duration_seconds) * 1000,
                    fade_seconds: fade,
                    original_volume: None,
                    last_volume: None,
                    observed_volume: None,
                    requested_state: false,
                    error: None,
                })
            }
            Command::Cancel => None,
        };
        let station = match self.station(duid) {
            Some(station) => station,
            None if next.is_none() => return Ok(json!({"timer":null})),
            None => self
                .stations
                .write()
                .unwrap()
                .entry(duid.to_owned())
                .or_default()
                .clone(),
        };
        let mut slot = station.lock().await;
        self.save(duid, next.as_ref()).await?;
        if let Some(old) = slot.as_ref().filter(|t| t.error.is_none()) {
            old.restore(registry);
        }
        let response = json!({"timer":next.as_ref().map(Timer::status)});
        *slot = next;
        Ok(response)
    }

    pub fn start(self: &Arc<Self>, runtime: Weak<Runtime>, registry: ConnectionRegistry) {
        let service = self.clone();
        tokio::spawn(async move {
            let mut clock = tokio::time::interval(Duration::from_secs(1));
            clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                clock.tick().await;
                let Some(runtime) = runtime.upgrade() else {
                    break;
                };
                let stations: Vec<_> = service.stations.read().unwrap().values().cloned().collect();
                for station in stations {
                    // Slow provider replies for one station cannot delay other stations.
                    let Ok(mut slot) = station.try_lock_owned() else {
                        continue;
                    };
                    let Some(timer) = slot.as_mut() else { continue };
                    let remaining = timer.ends_at_ms - Utc::now().timestamp_millis();
                    if timer.error.is_some()
                        || remaining > i64::from(timer.fade_seconds) * 1000 + 2000
                    {
                        continue;
                    }
                    let service = service.clone();
                    let registry = registry.clone();
                    let remote = runtime.snapshot().remote.clone();
                    tokio::spawn(async move {
                        if let Err(error) = service.tick(&mut slot, &registry, &remote).await {
                            tracing::warn!("music sleep timer: {error}");
                        }
                    });
                }
            }
        });
    }

    async fn tick(
        &self,
        slot: &mut Option<Timer>,
        registry: &ConnectionRegistry,
        remote: &crate::remote::RemoteServers,
    ) -> Result<()> {
        let Some(timer) = slot.as_mut() else {
            return Ok(());
        };
        let duid = timer.duid.clone();
        let remaining = timer.ends_at_ms - Utc::now().timestamp_millis();
        if remaining <= 0 {
            // Record the attempt before contacting providers. A restart after
            // an ambiguous delivery must not silence a newly selected song.
            let late = remaining < -60_000;
            timer.error = Some(
                if late {
                    "Срок таймера прошёл, пока сервер был недоступен"
                } else {
                    "Подтверждение остановки не получено"
                }
                .into(),
            );
            if let Err(error) = self.save(&duid, Some(timer)).await {
                timer.error = None;
                return Err(error);
            }
            if late {
                return Ok(());
            }
            let result = player::stop_music(registry, remote, &duid).await;
            timer.restore(registry);
            timer.original_volume = None;
            timer.last_volume = None;
            if let Err(error) = result {
                timer.error = Some(error.1.into());
                self.save(&duid, Some(timer)).await?;
            } else {
                self.save(&duid, None).await?;
                *slot = None;
            }
            return Ok(());
        }
        if !timer.requested_state {
            timer.requested_state = true;
            registry.send(&duid, StationCommand::RefreshPlayer);
        }
        let fade_ms = i64::from(timer.fade_seconds) * 1000;
        if remaining >= fade_ms || !registry.is_connected(&duid) {
            return Ok(());
        }
        let Some(current) = registry.player.volume(&duid) else {
            return Ok(());
        };
        let mut next = timer.clone();
        if timer.manual_volume(Some(current)) {
            next.fade_seconds = 0;
            next.original_volume = None;
            next.last_volume = None;
        } else {
            let original = *next.original_volume.get_or_insert(current);
            let level = ((i64::from(original) * remaining + fade_ms - 1) / fade_ms) as u8;
            next.observed_volume = Some(current);
            if level == next.last_volume.unwrap_or(original) {
                timer.observed_volume = Some(current);
                return Ok(());
            }
            next.last_volume = Some(level);
        }
        self.save(&duid, Some(&next)).await?;
        if let Some(level) = next.last_volume {
            if player::set_station_volume(registry, &duid, level) {
                // Keep hardware-volume observations current with the browser closed.
                registry.send(&duid, StationCommand::RefreshPlayer);
            }
        }
        *timer = next;
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    Set {
        duration_seconds: u32,
        fade_seconds: Option<u32>,
    },
    Status,
    Cancel,
}

pub fn definition() -> FunctionDefinition {
    FunctionDefinition {
        description: "Music sleep timer for this station. Set/change, check or cancel delayed playback stop including AI radio generation. For «через полчаса плавно выключи радио» execute immediately with action=set, duration_seconds=1800. Fade during the final fade_seconds (default 30, 0 for abrupt stop). Never use the call schedule field or an alarm for this. Set can_cache=false and confirm the returned result.".into(),
        kind: FunctionKind::Remote { has_response: true, directive: None },
        arguments_json_schema: Some(json!({"type":"object","properties":{
            "action":{"type":"string","enum":["set","status","cancel"]},
            "duration_seconds":{"type":"integer","minimum":1,"maximum":DAY},
            "fade_seconds":{"type":"integer","minimum":0,"maximum":DAY}
        },"required":["action"],"additionalProperties":false})),
    }
}

pub async fn voice(
    service: &SleepTimers,
    registry: &ConnectionRegistry,
    duid: &str,
    args: Option<&Value>,
) -> String {
    let input = args
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(|| anyhow!("Проверьте действие и длительность таймера сна"));
    let result = match input {
        Ok(input) => service.command(registry, duid, input).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(value) => value.to_string(),
        Err(error) => format!("Error: {error}"),
    }
}

pub async fn action(
    State(state): State<Arc<ApiState>>,
    Path(duid): Path<String>,
    Json(input): Json<Command>,
) -> Response {
    match state
        .schedules
        .sleep
        .command(&state.registry, &duid, input)
        .await
    {
        Ok(value) => Json(value).into_response(),
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}
