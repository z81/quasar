//! Occurrence-scoped playback and temporary station volume for musical alarms.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context};
use chrono::Utc;
use tokio::time::{sleep, timeout, Instant};
use uuid::Uuid;

use super::model::{Cleanup, VolumeBackup};
use super::time::stamp;
use super::{retire, AlarmChannel, AlarmVolume, ScheduleError, ScheduleMusic, Scheduler};
use crate::connections::{ConnectionRegistry, StationCommand};
use crate::player::set_station_volume;
use crate::remote::scheduled::{Phase, ScheduledPlayer};
use crate::remote::RemoteServers;

impl Scheduler {
    /// Serialize the volume setup and play request on this station. Once a
    /// preview starts, a due alarm can take its place during the five seconds.
    pub(crate) async fn lock_audio_start(&self, duid: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self
                .audio_starts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            locks.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = locks.get(duid).and_then(std::sync::Weak::upgrade) {
                existing
            } else {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.insert(duid.into(), Arc::downgrade(&lock));
                lock
            }
        };
        lock.lock_owned().await
    }

    /// Persist the baseline before changing the speaker. A later alarm takes over
    /// the original level even if the earlier run's cleanup arrives out of order.
    pub(crate) async fn prepare_volume(
        &self,
        registry: &ConnectionRegistry,
        duid: &str,
        run: &str,
        plan: Option<AlarmVolume>,
        restored: Option<u8>,
    ) -> anyhow::Result<bool> {
        let mut reported = restored;
        if plan.is_some() && reported.is_none() {
            let requested_at = std::time::Instant::now();
            registry.send_one(duid, StationCommand::RefreshPlayer);
            for _ in 0..8 {
                sleep(Duration::from_millis(100)).await;
                reported = registry.player.volume_reported_since(duid, requested_at);
                if reported.is_some() {
                    break;
                }
            }
        }
        let mut owners = self.volume_owners.lock().await;
        let previous = self
            .change(|doc| {
                let previous = doc.volumes.get(duid).map(|v| v.previous).or(reported);
                if let (Some(_), Some(previous)) = (plan, previous) {
                    doc.volumes.insert(
                        duid.into(),
                        VolumeBackup {
                            run_id: run.into(),
                            previous,
                        },
                    );
                }
                Ok(doc.volumes.get(duid).map(|v| v.previous))
            })
            .await?;
        if let Some(plan) = plan {
            if previous.is_none() {
                return Ok(false);
            }
            owners.insert(duid.into(), run.into());
            let initial = if plan.ramp_seconds == 0 {
                plan.target
            } else {
                plan.start
            };
            ensure!(
                set_station_volume(registry, duid, initial),
                "Колонка отключилась до изменения громкости"
            );
        } else if let Some(previous) = previous {
            ensure!(
                set_station_volume(registry, duid, previous),
                "Восстановление громкости ожидает подключения"
            );
            self.change(|doc| {
                doc.volumes.remove(duid);
                Ok(())
            })
            .await?;
            owners.remove(duid);
        }
        Ok(true)
    }

    pub(crate) async fn restore_volume(
        &self,
        registry: &ConnectionRegistry,
        duid: &str,
        run: &str,
    ) -> anyhow::Result<()> {
        // Serialize restoration with the next run's snapshot and first directive.
        let _start_guard = self.lock_audio_start(duid).await;
        let mut owners = self.volume_owners.lock().await;
        if owners.get(duid).is_some_and(|owner| owner != run) {
            return Ok(());
        }
        owners.remove(duid);
        let (_, doc) = self.read().await?;
        if let Some(saved) = doc.volumes.get(duid).filter(|v| v.run_id == run) {
            ensure!(
                set_station_volume(registry, duid, saved.previous),
                "Восстановление громкости ожидает подключения"
            );
            self.change(|doc| {
                if doc.volumes.get(duid).is_some_and(|v| v.run_id == run) {
                    doc.volumes.remove(duid);
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }

    fn start_ramp(
        self: &Arc<Self>,
        registry: ConnectionRegistry,
        duid: &str,
        run: &str,
        plan: AlarmVolume,
    ) {
        if plan.start == plan.target || plan.ramp_seconds == 0 {
            return;
        }
        let service = self.clone();
        let (duid, run) = (duid.to_owned(), run.to_owned());
        tokio::spawn(async move {
            let start = Instant::now();
            let mut level = plan.start;
            while level < plan.target {
                sleep(Duration::from_secs(1)).await;
                let owners = service.volume_owners.lock().await;
                if owners.get(&duid) != Some(&run) {
                    break;
                }
                let fraction =
                    (start.elapsed().as_secs_f64() / f64::from(plan.ramp_seconds)).min(1.);
                let next =
                    plan.start + (fraction * f64::from(plan.target - plan.start)).round() as u8;
                if next != level && !set_station_volume(&registry, &duid, next) {
                    break;
                }
                level = next;
            }
        });
    }

    pub(crate) fn watch_music(
        self: &Arc<Self>,
        registry: ConnectionRegistry,
        duid: &str,
        run: &str,
        player: ScheduledPlayer,
        volume: Option<AlarmVolume>,
    ) {
        let service = self.clone();
        let (duid, run) = (duid.to_owned(), run.to_owned());
        tokio::spawn(async move {
            let mut started = false;
            loop {
                match service.read().await {
                    Ok((_, doc))
                        if !doc.entries.iter().any(|e| {
                            e.schedule.duid == duid
                                && e.schedule.active_run_id.as_deref() == Some(&run)
                        }) =>
                    {
                        break
                    }
                    Err(_) => {
                        sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                    _ => {}
                }
                match player.phase(&run).await {
                    Ok(Phase::Playing) if !started => {
                        started = true;
                        let _ = service
                            .change(|doc| {
                                if let Some(entry) = doc.entries.iter_mut().find(|e| {
                                    e.schedule.duid == duid
                                        && e.schedule.active_run_id.as_deref() == Some(&run)
                                }) {
                                    entry.schedule.status = "ringing".into();
                                    entry.schedule.updated_at = stamp(Utc::now());
                                    if let Some(trace) = &mut entry.schedule.last_run_trace {
                                        trace.note(
                                            "Мост подтвердил воспроизведение выбранного трека",
                                        );
                                    }
                                }
                                Ok(())
                            })
                            .await;
                        if let Some(volume) = volume {
                            service.start_ramp(registry.clone(), &duid, &run, volume);
                        }
                    }
                    Ok(Phase::Ended) => {
                        // The provider released this occurrence (finished, paused, or replaced).
                        // Existing cleanup owns volume restoration, retries and UI state.
                        let result = service
                            .change(|doc| {
                                retire(
                                    doc,
                                    &duid,
                                    AlarmChannel::Music(run.clone()),
                                    "stopped",
                                    Utc::now(),
                                );
                                Ok(())
                            })
                            .await;
                        if result.is_ok() {
                            break;
                        }
                    }
                    _ => {}
                }
                sleep(Duration::from_secs(1)).await;
            }
        });
    }

    pub(crate) async fn preview(
        self: &Arc<Self>,
        registry: &ConnectionRegistry,
        remote: &RemoteServers,
        duid: &str,
        track: ScheduleMusic,
        plan: Option<AlarmVolume>,
    ) -> anyhow::Result<()> {
        let player = remote
            .scheduled_player(duid, track.source)
            .await
            .context("Музыкальный мост недоступен")?;
        let run = format!("preview-{}", Uuid::new_v4());
        let start_guard = self.lock_audio_start(duid).await;
        // The recovery record also prevents simultaneous tests. It is invisible
        // in the calendar and lets a restarted worker finish an interrupted stop.
        self.change(|doc| {
            if doc
                .entries
                .iter()
                .any(|e| e.schedule.duid == duid && e.schedule.active_run_id.is_some())
                || doc
                    .cleanup
                    .iter()
                    .any(|c| c.duid == duid && c.run_id.starts_with("preview-"))
            {
                return Err(ScheduleError::Conflict(
                    "На колонке уже звучит будильник или выполняется проверка".into(),
                ));
            }
            doc.cleanup.push(Cleanup {
                duid: duid.into(),
                run_id: run.clone(),
                schedule_id: Some(run.clone()),
                music: Some(track.source),
                stop_channel: true,
                claim: None,
                retry_at: Some(stamp(Utc::now() + chrono::Duration::seconds(35))),
            });
            Ok(())
        })
        .await?;
        let mut attempted = false;
        let result = async {
            let restored = self.sleep.cancel_for_alarm(registry, duid).await;
            if !self
                .prepare_volume(registry, duid, &run, plan, restored)
                .await?
            {
                return Err(ScheduleError::Conflict(
                    "Колонка ещё не сообщила текущую громкость".into(),
                )
                .into());
            }
            attempted = true;
            if !player.play(&run, &track.track_id).await? {
                attempted = false;
                anyhow::bail!("Выбранный трек недоступен");
            }
            drop(start_guard);
            timeout(Duration::from_secs(10), async {
                loop {
                    match player.phase(&run).await? {
                        Phase::Playing => return Ok(()),
                        Phase::Ended => anyhow::bail!("Трек остановился до начала проверки"),
                        Phase::Starting => sleep(Duration::from_millis(200)).await,
                    }
                }
            })
            .await
            .context("Колонка не подтвердила начало воспроизведения")??;
            if let Some(plan) = plan {
                self.start_ramp(registry.clone(), duid, &run, plan);
            }
            sleep(Duration::from_secs(5)).await;
            anyhow::Ok(())
        }
        .await;
        let stop = if attempted {
            player.stop(&run).await
        } else {
            Ok(())
        };
        let restore = self.restore_volume(registry, duid, &run).await;
        if stop.is_ok() && restore.is_ok() {
            self.change(|doc| {
                doc.cleanup.retain(|c| c.run_id != run);
                Ok(())
            })
            .await?;
        } else {
            self.change(|doc| {
                if let Some(cleanup) = doc.cleanup.iter_mut().find(|c| c.run_id == run) {
                    cleanup.retry_at = None;
                }
                Ok(())
            })
            .await?;
        }
        stop?;
        restore?;
        result
    }
}
