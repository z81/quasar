//! Queue scheduled occurrences through the existing station connection.

use std::sync::{Arc, OnceLock, Weak};

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::json;

use crate::connections::{ConnectionRegistry, StationCommand};
use crate::control::{CommandFeedback, Control};
use crate::schedules::{Delivery, Kind, MusicSource, Schedule};

/// Called by one FIFO consumer per station socket, preserving native start/stop
/// ordering even when a database round trip is slower than the next event.
pub async fn observe(
    service: &crate::schedules::Scheduler,
    duid: &str,
    alarms: Vec<(String, bool)>,
) {
    match service.list_all(duid).await {
        Ok(items) => {
            for item in items {
                if let Some(run_id) = item.active_run_id.as_deref() {
                    let playing = alarms
                        .iter()
                        .find(|(id, _)| id == run_id)
                        .is_some_and(|(_, playing)| *playing);
                    // The scheduler ignores false until this occurrence was observed ringing.
                    if let Err(error) = service.acknowledge_alarm(duid, run_id, playing).await {
                        tracing::warn!("cannot update native alarm state: {error}");
                    }
                }
            }
        }
        Err(error) => tracing::warn!("cannot read managed alarms for native state: {error}"),
    }
}

pub struct StationDelivery {
    pub registry: ConnectionRegistry,
    pub control: Arc<Control>,
    // The runtime owns the scheduler. Keep a weak link to its current provider
    // configuration so saved schedules follow settings changes without a cycle.
    pub runtime: OnceLock<Weak<crate::runtime::Runtime>>,
}

impl StationDelivery {
    fn context(&self) -> Result<Arc<crate::uniproxy::UniproxyContext>> {
        Ok(self
            .runtime
            .get()
            .and_then(Weak::upgrade)
            .context("Сервисы музыки ещё не подключены")?
            .snapshot())
    }

    async fn speak(&self, item: &Schedule, text: String) -> Result<CommandFeedback> {
        let feedback = self
            .control
            .create(
                &item.duid,
                &item.duid,
                "push-raw",
                json!({"eventText": text, "scheduleId": item.id}),
            )
            .await?;
        let delivered = self.registry.send_one(
            &item.duid,
            StationCommand::Tracked {
                feedback: feedback.clone(),
                command: Box::new(StationCommand::Speak { text }),
            },
        );
        feedback.delivered(usize::from(delivered)).await;
        if !delivered {
            feedback
                .failed("Колонка отключилась до отправки сигнала")
                .await;
            anyhow::bail!("Колонка отключилась до отправки сигнала");
        }
        Ok(feedback)
    }
}

#[async_trait]
impl Delivery for StationDelivery {
    fn connected(&self, duid: &str) -> bool {
        self.registry.is_connected(duid)
    }

    async fn calendars(&self) -> Result<Vec<crate::schedules::CalendarChoice>> {
        let mut choices = vec![];
        for snapshot in self.context()?.mcp.dashboard().await {
            if snapshot.stale || snapshot.grouping != "registry" {
                continue;
            }
            for entity in snapshot
                .devices
                .into_iter()
                .flat_map(|device| device.entities)
            {
                if entity.domain == "calendar" {
                    choices.push(crate::schedules::CalendarChoice {
                        source: snapshot.source.clone(),
                        entity_id: entity.id,
                        name: entity.name,
                    });
                }
            }
        }
        choices.sort_by(|a, b| {
            (&a.name, &a.source, &a.entity_id).cmp(&(&b.name, &b.source, &b.entity_id))
        });
        Ok(choices)
    }

    async fn meetings(&self, source: &str, entity_id: &str) -> Result<Vec<chrono::DateTime<Utc>>> {
        let runtime = self.context()?;
        let server = runtime
            .config
            .mcp_servers
            .iter()
            .find(|s| s.prefix == source)
            .context("unknown calendar source")?;
        let token = server
            .token
            .as_deref()
            .context("calendar source missing token")?;
        crate::home_assistant::registry::calendar_starts(&server.url, token, entity_id).await
    }

    async fn deliver(&self, item: &Schedule, run_id: &str) -> Result<()> {
        if item.kind == Kind::Reminder {
            // Queue the spoken text independently so even an ambiguous or slow
            // music request cannot swallow the reminder.
            let feedback = self
                .speak(item, format!("Напоминание. {}", item.text))
                .await?;
            if let Some(music) = &item.music {
                let result = self
                    .context()?
                    .remote
                    .schedule_music(&item.duid, music.source, run_id, Some(&music.track_id))
                    .await;
                match result {
                    Ok(true) => {
                        feedback
                            .action("Музыка напоминания", "sent", Some(&music.title))
                            .await
                    }
                    Ok(false) => {
                        feedback
                            .action("Музыка напоминания", "failed", Some("Трек недоступен"))
                            .await
                    }
                    Err(error) => {
                        feedback
                            .action("Музыка напоминания", "failed", Some(&error.to_string()))
                            .await
                    }
                }
            }
            return Ok(());
        }

        let context = self.context()?;
        let _start_guard = context.schedules.lock_audio_start(&item.duid).await;
        let restored = context
            .schedules
            .sleep
            .cancel_for_alarm(&self.registry, &item.duid)
            .await;
        let native = self.registry.alarm_support(&item.duid) != Some(false);
        if let Some(music) = &item.music {
            let provider = match music.source {
                MusicSource::Spotify => "Spotify",
                MusicSource::Generated => "Stable Audio",
            };
            let _ = context
                .schedules
                .note_run(&item.duid, run_id, &format!("Выбран трек · {provider}"))
                .await;
            let fallback_reason = if let Some(player) = context
                .remote
                .scheduled_player(&item.duid, music.source)
                .await
            {
                // An older speaker may have no volume report yet. Keep its alarm
                // audible at its own volume if a recoverable baseline is missing.
                let configured = context
                    .schedules
                    .prepare_volume(&self.registry, &item.duid, run_id, item.volume, restored)
                    .await?;
                if !configured {
                    tracing::warn!(schedule_id = %item.id, "no fresh volume report, using current station volume");
                }
                let _ = context
                    .schedules
                    .note_run(&item.duid, run_id, "Запрошен запуск у музыкального моста")
                    .await;
                if player.play(run_id, &music.track_id).await? {
                    // Playback has already been requested; diagnostics must never prevent cleanup.
                    let _ = context
                        .schedules
                        .note_run(&item.duid, run_id, "Музыкальный мост принял команду")
                        .await;
                    context.schedules.watch_music(
                        self.registry.clone(),
                        &item.duid,
                        run_id,
                        player,
                        item.volume.filter(|_| configured),
                    );
                    return Ok(());
                }
                "Музыкальный мост отклонил запуск трека"
            } else {
                "Для этой колонки не найден доступный музыкальный мост"
            };
            let _ = context
                .schedules
                .note_run(&item.duid, run_id, fallback_reason)
                .await;
            context
                .schedules
                .prepare_volume(&self.registry, &item.duid, run_id, None, restored)
                .await?;
            // A definite pre-play rejection lets this occurrence safely fall
            // back. Record the chosen channel before sending any sound.
            context
                .schedules
                .use_alarm_fallback(&item.duid, run_id, native)
                .await?;
            tracing::warn!(schedule_id = %item.id, ?music.source, "alarm track unavailable, using fallback");
            if !native {
                self.speak(item, item.title.clone()).await?;
                let _ = context
                    .schedules
                    .note_run(
                        &item.duid,
                        run_id,
                        "Колонке отправлено голосовое объявление",
                    )
                    .await;
                return Ok(());
            }
        } else {
            context
                .schedules
                .prepare_volume(&self.registry, &item.duid, run_id, None, restored)
                .await?;
        }
        ensure!(native, "Колонка не поддерживает нативные будильники");
        let directive = crate::alarm_protocol::start(
            run_id,
            &item.title,
            &item.timezone,
            Utc::now() + Duration::seconds(2),
            item.volume,
        )?;
        ensure!(
            self.registry.send_one(
                &item.duid,
                StationCommand::Directives {
                    directives: vec![directive],
                }
            ),
            "Колонка отключилась до отправки будильника"
        );
        let _ = context
            .schedules
            .note_run(
                &item.duid,
                run_id,
                "Колонке отправлена команда штатного звонка",
            )
            .await;
        // A successful enqueue is not confirmation that sound was played.
        Ok(())
    }

    async fn stop(&self, duid: &str, run_id: &str, music: Option<MusicSource>) -> Result<()> {
        if let Some(source) = music {
            let context = self.context()?;
            let (audio, volume) = tokio::join!(
                context.remote.schedule_music(duid, source, run_id, None),
                context
                    .schedules
                    .restore_volume(&self.registry, duid, run_id),
            );
            audio?;
            volume?;
            return Ok(());
        }
        ensure!(
            self.registry.send_one(
                duid,
                StationCommand::Directives {
                    directives: vec![
                        crate::alarm_protocol::stop(),
                        crate::alarm_protocol::cancel(run_id)
                    ],
                }
            ),
            "Остановка будет отправлена после подключения колонки"
        );
        Ok(())
    }

    async fn cancel(&self, duid: &str, run_id: &str) -> Result<()> {
        ensure!(
            self.registry.send_one(
                duid,
                StationCommand::Directives {
                    directives: vec![crate::alarm_protocol::cancel(run_id)],
                }
            ),
            "Удаление завершённого будильника ожидает подключения колонки"
        );
        Ok(())
    }
}
