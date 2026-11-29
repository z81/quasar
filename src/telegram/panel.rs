mod shortcuts;

use super::{
    access::{self, Grants},
    commands::{station_key, Reply},
    Controller,
};
use crate::{
    api::ApiState,
    player::{self, PlayerStatus},
    schedules::Kind,
    stations::StationSummary,
};
use chrono::DateTime;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shortcuts::Shortcut;
use std::{collections::HashMap, sync::Arc, time::Duration};

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Panel {
    pub message: Option<i64>,
    pub pinned: bool,
    pub home: bool,
    pub digest: String,
    shortcuts: Vec<Shortcut>,
    candidates: Vec<Shortcut>,
}

#[derive(Default)]
struct Snapshot {
    online: bool,
    player: Option<PlayerStatus>,
    alarm: Option<String>,
}

impl Snapshot {
    async fn load(api: &ApiState, station: &StationSummary, music: bool, schedule: bool) -> Self {
        let id = &station.duid;
        let online = api.registry.is_connected(id);
        let runtime = api.runtime.snapshot();
        let (player, alarm) = tokio::join!(
            async {
                if music && online {
                    Some(player::status(&api.registry, &runtime.remote, id).await)
                } else {
                    None
                }
            },
            async {
                if !schedule {
                    return None;
                }
                let Ok(items) = api.schedules.list(id).await else {
                    return Some("Расписание временно недоступно".into());
                };
                let next = items
                    .iter()
                    .filter(|item| item.enabled && item.kind == Kind::Alarm)
                    .filter_map(|item| {
                        Some((
                            DateTime::parse_from_rfc3339(item.next_run_at.as_deref()?).ok()?,
                            item,
                        ))
                    })
                    .min_by_key(|(time, _)| *time);
                Some(
                    next.map(|(at, item)| {
                        let local = item
                            .timezone
                            .parse::<Tz>()
                            .map(|z| at.with_timezone(&z).format("%d.%m %H:%M").to_string())
                            .unwrap_or_else(|_| at.to_rfc3339());
                        format!("Будильник · {local} · {}", item.title)
                    })
                    .unwrap_or_else(|| "Ближайших будильников нет".into()),
                )
            }
        );
        Self {
            online,
            player,
            alarm,
        }
    }

    fn render(&self, station: &StationSummary, grants: &Grants, panel: &Panel) -> Reply {
        let mut reply = Reply::new(format!(
            "{} · {}",
            station.name,
            if self.online {
                "онлайн"
            } else {
                "офлайн"
            }
        ));
        if grants.command("/status", "") {
            if let Some(player) = &self.player {
                let state = match player.state.as_str() {
                    "playing" => "Играет",
                    "paused" => "На паузе",
                    "buffering" => "Загрузка",
                    "unknown" => "Состояние плеера неизвестно",
                    _ => "Остановлено",
                };
                reply.text.push_str(&format!("\n{state}"));
                if let Some(title) = &player.title {
                    reply.text.push_str(" · ");
                    if let Some(artist) = &player.artist {
                        reply.text.push_str(artist);
                        reply.text.push_str(" — ");
                    }
                    reply.text.push_str(title);
                }
                if let Some(v) = player.volume {
                    reply.text.push_str(&format!("\nГромкость · {v}%"));
                }
                let mut row = vec![];
                if player.capabilities.previous {
                    row.push(("⏮", "/previous"));
                }
                if matches!(player.state.as_str(), "playing" | "buffering") {
                    row.push(("⏸ Пауза", "/pause"));
                } else if player.capabilities.resume {
                    row.push(("▶ Продолжить", "/play"));
                }
                if player.capabilities.next {
                    row.push(("⏭", "/next"));
                }
                if !row.is_empty() {
                    reply.row(&row);
                }
                if player.volume.is_some() && player.capabilities.set_volume {
                    reply.row(&[("Тише −5%", "/panelvol -5"), ("Громче +5%", "/panelvol +5")]);
                }
            }
        }
        if grants.command("/alarms", "") {
            if let Some(alarm) = &self.alarm {
                reply.text.push_str(&format!("\n{alarm}"));
            }
        }
        let pins: Vec<_> = panel
            .shortcuts
            .iter()
            .filter(|p| p.available(&station.duid, grants))
            .collect();
        for row in pins.chunks(2) {
            reply.keyboard.push(
                row.iter()
                    .map(|p| (p.label.clone(), format!("/quick run {}", p.id)))
                    .collect(),
            );
        }
        reply.row(&[("Разделы", "/sections"), ("Быстрые кнопки", "/shortcuts")]);
        reply.row(&[("Колонки", "/devices"), ("Обновить", "/menu")]);
        reply.row(&[if panel.pinned {
            ("Открепить", "/pinpanel off")
        } else {
            ("Закрепить", "/pinpanel")
        }]);
        reply.home = true;
        reply
    }
}

pub(super) async fn home(
    api: &ApiState,
    station: &StationSummary,
    grants: &Grants,
    panel: &Panel,
) -> Reply {
    Snapshot::load(
        api,
        station,
        grants.command("/status", ""),
        grants.command("/alarms", ""),
    )
    .await
    .render(station, grants, panel)
}

pub(super) fn fingerprint(reply: &Reply) -> String {
    let bytes = serde_json::to_vec(&(&reply.text, &reply.keyboard)).expect("text keyboard");
    hex::encode(&Sha256::digest(bytes)[..12])
}

// Only explicitly pinned dashboards on the home screen receive background edits.
pub(super) async fn refresh_loop(ctx: Arc<Controller>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let Ok((_, initial)) = ctx.read().await else {
            continue;
        };
        if !initial.enabled || !initial.panels.values().any(|p| p.pinned && p.home) {
            continue;
        }
        let Ok(stations) = ctx.api.storage.list().await else {
            continue;
        };
        let mut snapshots = HashMap::new();
        for (chat, initial_panel) in &initial.panels {
            if !initial_panel.pinned || !initial_panel.home {
                continue;
            }
            let Some(grants) = access::grants(&initial, *chat) else {
                continue;
            };
            let Some(station) = selected(&stations, initial.selected_for(*chat), &grants) else {
                continue;
            };
            let music = grants.command("/status", "");
            let alarms = grants.command("/alarms", "");
            let cache_key = (station.duid.clone(), music, alarms);
            if !snapshots.contains_key(&cache_key) {
                snapshots.insert(
                    cache_key.clone(),
                    Snapshot::load(&ctx.api, station, music, alarms).await,
                );
            }
            let _edit = ctx.edits.lock().await;
            let Ok((old, mut current)) = ctx.read().await else {
                break;
            };
            if !current.enabled || current.epoch != initial.epoch {
                break;
            }
            let Some(grants) = access::grants(&current, *chat) else {
                continue;
            };
            if selected(&stations, current.selected_for(*chat), &grants).map(|s| &s.duid)
                != Some(&station.duid)
            {
                continue;
            }
            let Some(panel) = current.panels.get_mut(chat) else {
                continue;
            };
            let Some(msg) = panel.message else { continue };
            if !panel.pinned
                || !panel.home
                || panel.message != initial_panel.message
                || panel.digest != initial_panel.digest
            {
                continue;
            }
            let mut reply = snapshots[&cache_key].render(station, &grants, panel);
            super::commands::bind(&mut reply, &station_key(station), '~', &grants);
            if current.chat == Some(*chat) {
                reply.row(&[("Доступ пользователей", "/users")]);
            }
            let digest = fingerprint(&reply);
            if digest == panel.digest {
                continue;
            }
            match ctx.bot.edit(&current.token, *chat, msg, &reply).await {
                Ok(()) => panel.digest = digest,
                Err(e) if e.edit_missing => {
                    panel.message = None;
                    panel.pinned = false;
                    panel.home = false;
                }
                Err(_) => continue,
            }
            let _ = ctx.store(&old, &current).await;
        }
    }
}

pub(super) fn selected<'a>(
    stations: &'a [StationSummary],
    preferred: Option<&str>,
    grants: &Grants,
) -> Option<&'a StationSummary> {
    let mut allowed = stations
        .iter()
        .filter(|s| !s.duid.is_empty() && s.duid != "all" && grants.station(&s.duid));
    if let Some(station) = preferred.and_then(|id| allowed.clone().find(|s| s.duid == id)) {
        return Some(station);
    }
    let first = allowed.next()?;
    allowed.next().is_none().then_some(first)
}
