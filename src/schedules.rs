//! Persistent station alarms, timers and spoken reminders. Claims are saved before any
//! command is queued, and ambiguous reminder deliveries are never replayed.

mod audio;
mod calendar;
pub use calendar::CalendarChoice;
mod engine;
mod model;
mod time;
mod timers;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use async_trait::async_trait;
use chrono::{Duration, Utc};
use serde_json::Value;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::storage::Storage;
use model::{Cleanup, Document, Entry};
use time::{parse_stamp, stamp, validate};

pub use model::{
    AlarmVolume, CreateTimer, Input, Kind, MusicSource, Result, Rule, Schedule, ScheduleError,
    ScheduleMusic,
};
pub(crate) use time::validate_music;

const KEY: &str = "schedules:v1";
const MAX_TOTAL: usize = 1000;
const MAX_STATION: usize = 200;
const PENDING_STOP: &str = "Остановка сигнала ожидает подключения колонки";

#[async_trait]
pub trait Delivery: Send + Sync {
    fn connected(&self, duid: &str) -> bool;
    async fn calendars(&self) -> anyhow::Result<Vec<CalendarChoice>>;
    async fn meetings(
        &self,
        source: &str,
        entity_id: &str,
    ) -> anyhow::Result<Vec<chrono::DateTime<Utc>>>;
    async fn deliver(&self, item: &Schedule, run_id: &str) -> anyhow::Result<()>;
    /// Native stops affect the shared alarm channel. Music stops address one occurrence.
    async fn stop(
        &self,
        duid: &str,
        run_id: &str,
        music: Option<MusicSource>,
    ) -> anyhow::Result<()>;
    /// Delete an occurrence known to have ended, without stopping other alarms.
    async fn cancel(&self, duid: &str, run_id: &str) -> anyhow::Result<()>;
}

#[derive(Clone, Copy)]
enum ActiveSignal<'a> {
    Schedule(&'a str),
    Wake { id: &'a str, run: &'a str },
    Occurrence(&'a str),
}

pub struct Scheduler {
    pub sleep: Arc<crate::music_sleep::SleepTimers>,
    storage: Arc<Storage>,
    delivery: Arc<dyn Delivery>,
    changes: Mutex<()>,
    cleanup_finished: tokio::sync::watch::Sender<()>,
    audio_starts: std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<Mutex<()>>>>,
    volume_owners: Mutex<std::collections::HashMap<String, String>>,
    started: AtomicBool,
    calendars_ready: AtomicBool,
}

impl Scheduler {
    pub async fn load(storage: Arc<Storage>, delivery: Arc<dyn Delivery>) -> Result<Arc<Self>> {
        let service = Arc::new(Self {
            sleep: crate::music_sleep::SleepTimers::load(storage.clone())
                .await
                .map_err(unavailable)?,
            storage,
            delivery,
            changes: Mutex::new(()),
            cleanup_finished: tokio::sync::watch::channel(()).0,
            volume_owners: Default::default(),
            audio_starts: Default::default(),
            started: AtomicBool::new(false),
            calendars_ready: AtomicBool::new(false),
        });
        if service.storage.is_persistent() {
            let value = serde_json::to_value(Document::default()).map_err(unavailable)?;
            service
                .storage
                .insert_control_value(KEY, &value)
                .await
                .map_err(unavailable)?;
            service.read().await?;
        }
        Ok(service)
    }

    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) || !self.storage.is_persistent() {
            return;
        }
        let calendars = self.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(std::time::Duration::from_secs(60));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                match calendars.refresh_calendars().await {
                    Ok(()) => calendars.calendars_ready.store(true, Ordering::Release),
                    Err(err) => tracing::warn!("calendar sync: {err}"),
                }
            }
        });
        let service = self.clone();
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(std::time::Duration::from_secs(1));
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                if let Err(error) = service.tick().await {
                    tracing::warn!("scheduler tick failed: {error}");
                }
            }
        });
    }

    pub(crate) async fn active_rings(&self) -> Result<Vec<Schedule>> {
        let (_, doc) = self.read().await?;
        Ok(doc.entries.into_iter().map(|entry| entry.schedule)
            .filter(|s| s.active_run_id.is_some() && matches!(s.status.as_str(), "sent" | "ringing"))
            .collect())
    }

    pub async fn list(&self, duid: &str) -> Result<Vec<Schedule>> {
        Ok(self
            .list_all(duid)
            .await?
            .into_iter()
            .filter(|item| item.kind != Kind::Timer)
            .collect())
    }

    pub async fn list_all(&self, duid: &str) -> Result<Vec<Schedule>> {
        self.require_station(duid).await?;
        let (_, doc) = self.read().await?;
        let mut items: Vec<_> = doc
            .entries
            .into_iter()
            .filter(|entry| entry.schedule.duid == duid)
            .map(|mut entry| {
                if entry.schedule.kind != Kind::Timer {
                    entry.schedule.upcoming = entry.upcoming()?;
                }
                Ok(entry.schedule)
            })
            .collect::<Result<Vec<_>>>()?;
        items.sort_by_cached_key(|item| {
            (
                item.next_run_at.is_none(),
                item.next_run_at
                    .as_deref()
                    .and_then(|at| parse_stamp(at).ok()),
                parse_stamp(&item.created_at).ok(),
            )
        });
        Ok(items)
    }

    pub(crate) async fn item(&self, duid: &str, id: &str) -> Result<Schedule> {
        let (_, mut doc) = self.read().await?;
        let entry = find_mut(&mut doc, duid, id)?;
        let mut item = entry.schedule.clone();
        if item.kind != Kind::Timer {
            item.upcoming = entry.upcoming()?;
        }
        Ok(item)
    }

    pub(crate) async fn set_music(
        &self,
        duid: &str,
        id: &str,
        mut music: Option<ScheduleMusic>,
    ) -> Result<Schedule> {
        if let Some(music) = &mut music {
            validate_music(music)?;
        }
        self.require_station(duid).await?;
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            calendar(entry)?;
            editable(entry)?;
            entry.schedule.music = music.clone();
            entry.schedule.updated_at = stamp(Utc::now());
            Ok(entry.schedule.clone())
        })
        .await
    }

    pub(crate) async fn set_volume(
        &self,
        duid: &str,
        id: &str,
        volume: Option<AlarmVolume>,
    ) -> Result<Schedule> {
        if let Some(plan) = volume {
            plan.validate()?;
        }
        self.require_station(duid).await?;
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            editable(entry)?;
            if entry.schedule.kind != Kind::Alarm {
                return Err(ScheduleError::Invalid(
                    "Нарастание доступно для будильников.".into(),
                ));
            }
            entry.schedule.volume = volume;
            entry.schedule.updated_at = stamp(Utc::now());
            Ok(entry.schedule.clone())
        })
        .await
    }

    pub async fn create(&self, duid: &str, input: Input) -> Result<Schedule> {
        self.require_station(duid).await?;
        let now = Utc::now();
        let (input, next, meetings) = self.prepare(input, now).await?;
        let id = Uuid::new_v4().to_string();
        self.change(|doc| {
            ensure_capacity(doc, duid)?;
            let schedule = Schedule {
                id: id.clone(),
                duid: duid.to_owned(),
                kind: input.kind,
                title: input.title.clone(),
                text: input.text.clone(),
                music: input.music.clone(),
                volume: input.volume,
                rule: input.rule.clone(),
                time: input.time.clone(),
                date: input.date.clone(),
                weekdays: input.weekdays.clone(),
                timezone: input.timezone.clone(),
                enabled: input.enabled,
                next_run_at: next.clone(),
                last_run_at: None,
                last_run_trace: None,
                calendar_error: None,
                upcoming: vec![],
                status: if input.enabled {
                    "scheduled"
                } else {
                    "disabled"
                }
                .into(),
                last_error: None,
                active_run_id: None,
                active_music: None,
                ringing_until: None,
                snoozed_until: None,
                duration_seconds: None,
                remaining_ms: None,
                created_at: stamp(now),
                updated_at: stamp(now),
            };
            doc.entries.push(Entry {
                schedule: schedule.clone(),
                regular_next_at: next.clone(),
                meetings: meetings.clone(),
                consumed_meeting_days: vec![],
                claim: None,
            });
            Ok(schedule)
        })
        .await
    }

    pub async fn update(&self, duid: &str, id: &str, input: Input) -> Result<Schedule> {
        self.save_input(duid, id, input, None).await
    }

    // Calendar queries may run concurrently with edits from the dashboard. A
    // recurrence edit changes only timing and keeps the current title, track and volume.
    pub(crate) async fn update_recurrence(
        &self,
        original: &Schedule,
        input: Input,
    ) -> Result<Schedule> {
        self.save_input(&original.duid, &original.id, input, Some(original))
            .await
    }

    async fn save_input(
        &self,
        duid: &str,
        id: &str,
        input: Input,
        original: Option<&Schedule>,
    ) -> Result<Schedule> {
        self.require_station(duid).await?;
        let now = Utc::now();
        let (input, next, meetings) = self.prepare(input, now).await?;
        let original_timing = original.map(|s| (s.input(), &s.next_run_at));
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            calendar(entry)?;
            editable(entry)?;
            let item = &mut entry.schedule;
            if let Some((before, expected_next)) = &original_timing {
                if !same_timing(item, before) || &item.next_run_at != *expected_next {
                    return Err(ScheduleError::Conflict(
                        "Расписание изменилось. Откройте запись заново.".into(),
                    ));
                }
            }
            let calendar_changed = !same_timing(item, &input);
            item.rule = input.rule.clone();
            item.kind = input.kind;
            if original.is_none() {
                item.title = input.title.clone();
                item.text = input.text.clone();
                item.music = input.music.clone();
                item.volume = input.volume;
            }
            item.time = input.time.clone();
            item.date = input.date.clone();
            item.weekdays = input.weekdays.clone();
            item.timezone = input.timezone.clone();
            item.enabled = input.enabled;
            item.updated_at = stamp(now);
            if calendar_changed {
                entry.meetings = meetings.clone();
                entry.consumed_meeting_days.clear();
                item.calendar_error = None;
                item.snoozed_until = None;
                item.status = if input.enabled {
                    "scheduled"
                } else {
                    "disabled"
                }
                .into();
                item.last_error = None;
                entry.regular_next_at = next.clone();
            }
            entry.refresh_next();
            Ok(entry.schedule.clone())
        })
        .await
    }

    pub async fn set_enabled(&self, duid: &str, id: &str, enabled: bool) -> Result<Schedule> {
        self.require_station(duid).await?;
        let window = if enabled {
            let (_, mut doc) = self.read().await?;
            let entry = find_mut(&mut doc, duid, id)?;
            if !entry.schedule.enabled {
                if let Some(Rule::Meetings {
                    source, entity_id, ..
                }) = &entry.schedule.rule
                {
                    Some((
                        entry.schedule.rule.clone(),
                        self.calendar_window(source, entity_id).await?,
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            calendar(entry)?;
            editable(entry)?;
            if entry.schedule.enabled == enabled {
                return Ok(entry.schedule.clone());
            }
            let mut input = entry.schedule.input();
            input.enabled = enabled;
            let (_, next) = validate(input, Utc::now())?;
            let next = match (&entry.schedule.rule, enabled) {
                (Some(Rule::Meetings { before_minutes, .. }), true) => {
                    let (_, starts) = window
                        .as_ref()
                        .filter(|(rule, _)| *rule == entry.schedule.rule)
                        .ok_or_else(|| {
                            ScheduleError::Conflict(
                                "Расписание изменилось. Включите ещё раз".into(),
                            )
                        })?;
                    entry.meetings = calendar::meeting_times(
                        &entry.schedule.timezone,
                        *before_minutes,
                        starts,
                        &entry.consumed_meeting_days,
                    )?;
                    entry.schedule.calendar_error = None;
                    entry.next_regular(Utc::now())?
                }
                _ => next,
            };
            entry.schedule.enabled = enabled;
            entry.schedule.snoozed_until = None;
            entry.schedule.status = if enabled { "scheduled" } else { "disabled" }.into();
            entry.schedule.last_error = None;
            entry.schedule.updated_at = stamp(Utc::now());
            entry.regular_next_at = next;
            entry.refresh_next();
            Ok(entry.schedule.clone())
        })
        .await
    }

    pub async fn skip_next(&self, duid: &str, id: &str, expected_at: &str) -> Result<Schedule> {
        self.require_station(duid).await?;
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            editable(entry)?;
            let item = &entry.schedule;
            let now = Utc::now();
            if item.kind != Kind::Alarm
                || !item.enabled
                || item.calendar_error.is_some()
                || (item.weekdays.is_empty() && item.rule.is_none())
                || item.snoozed_until.is_some()
                || entry.regular_next_at.as_deref() != Some(expected_at)
            {
                return Err(ScheduleError::Conflict(
                    "Ближайший звонок изменился или этот будильник не повторяется".into(),
                ));
            }
            let occurrence = parse_stamp(expected_at)?;
            if occurrence <= now {
                return Err(ScheduleError::Conflict(
                    "Время этого звонка уже наступило".into(),
                ));
            }
            entry.consume_meeting(occurrence)?;
            entry.regular_next_at = entry.next_regular(occurrence)?;
            entry.schedule.updated_at = stamp(now);
            entry.refresh_next();
            Ok(entry.schedule.clone())
        })
        .await
    }

    pub async fn delete(&self, duid: &str, id: &str) -> Result<()> {
        self.require_station(duid).await?;
        self.change(|doc| {
            let entry = find_mut(doc, duid, id)?;
            calendar(entry)?;
            editable(entry)?;
            doc.entries
                .retain(|entry| !(entry.schedule.duid == duid && entry.schedule.id == id));
            Ok(())
        })
        .await
    }

    pub async fn stop(&self, duid: &str, id: &str) -> Result<Schedule> {
        self.end_alarm(duid, ActiveSignal::Schedule(id), false)
            .await
    }

    pub async fn snooze(&self, duid: &str, id: &str) -> Result<Schedule> {
        self.end_alarm(duid, ActiveSignal::Schedule(id), true).await
    }

    pub async fn stop_all(&self, duid: &str) -> Result<Option<(Schedule, bool)>> {
        self.require_station(duid).await?;
        self.change(|doc| {
            let mut active = doc
                .entries
                .iter()
                .map(|entry| &entry.schedule)
                .filter(|item| item.duid == duid && item.active_run_id.is_some());
            let Some(first) = active.next() else {
                return Ok(None);
            };
            let id = first.id.clone();
            let stops_native =
                first.active_music.is_none() || active.any(|item| item.active_music.is_none());
            ensure_no_claims(doc, duid)?;
            retire(doc, duid, AlarmChannel::All, "stopped", Utc::now());
            Ok(Some((
                find_mut(doc, duid, &id)?.schedule.clone(),
                stops_native,
            )))
        })
        .await
    }

    pub async fn wait_for_alarm_stop(&self, duid: &str, run_id: &str) -> Result<()> {
        let mut changes = self.cleanup_finished.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let (_, doc) = self.read().await?;
                if !doc
                    .cleanup
                    .iter()
                    .any(|item| item.duid == duid && item.run_id == run_id)
                {
                    return Ok(());
                }
                changes.changed().await.map_err(unavailable)?;
            }
        })
        .await
        .map_err(|_| {
            ScheduleError::Conflict("Колонка не подтвердила остановку будильника вовремя".into())
        })?
    }

    pub async fn wake(&self, duid: &str, id: &str, run_id: &str) -> Result<Schedule> {
        self.end_alarm(duid, ActiveSignal::Wake { id, run: run_id }, false)
            .await
    }

    /// A chat button addresses exactly the occurrence visible when its message was sent.
    pub(crate) async fn end_occurrence(
        &self,
        duid: &str,
        run: &str,
        snooze: bool,
    ) -> Result<Schedule> {
        self.end_alarm(duid, ActiveSignal::Occurrence(run), snooze)
            .await
    }

    async fn end_alarm(
        &self,
        duid: &str,
        signal: ActiveSignal<'_>,
        snooze: bool,
    ) -> Result<Schedule> {
        self.require_station(duid).await?;
        self.change(|doc| {
            let inactive = || {
                ScheduleError::Conflict(
                    "Этот будильник или таймер сейчас не звонит либо не поддерживает повтор".into(),
                )
            };
            let target = match signal {
                ActiveSignal::Schedule(id) => find_mut(doc, duid, id)?,
                ActiveSignal::Wake { id, run } => {
                    let target = find_mut(doc, duid, id)?;
                    if target.schedule.kind != Kind::Alarm
                        || target.schedule.active_run_id.as_deref() != Some(run)
                    {
                        return Err(inactive());
                    }
                    target
                }
                ActiveSignal::Occurrence(run) => doc
                    .entries
                    .iter_mut()
                    .find(|entry| {
                        entry.schedule.duid == duid
                            && entry.schedule.active_run_id.as_deref() == Some(run)
                    })
                    .ok_or_else(inactive)?,
            };
            if !target.schedule.kind.rings()
                || target.schedule.active_run_id.is_none()
                || (snooze && target.schedule.kind != Kind::Alarm)
            {
                return Err(inactive());
            }
            let id = target.schedule.id.clone();
            let channel = AlarmChannel::of(&target.schedule);
            ensure_no_claims(doc, duid)?;
            retire(doc, duid, channel, "stopped", Utc::now());
            let target = find_mut(doc, duid, &id)?;
            if snooze {
                target.schedule.snoozed_until = Some(stamp(Utc::now() + Duration::minutes(10)));
                target.schedule.enabled = true;
                target.schedule.status = "snoozed".into();
                target.refresh_next();
            }
            Ok(target.schedule.clone())
        })
        .await
    }

    pub async fn acknowledge_alarm(&self, duid: &str, run_id: &str, playing: bool) -> Result<()> {
        self.change(|doc| {
            if let Some(entry) = doc.entries.iter_mut().find(|entry| {
                entry.schedule.duid == duid
                    && entry.schedule.active_run_id.as_deref() == Some(run_id)
                    && entry.schedule.active_music.is_none()
            }) {
                if playing {
                    if let Some(trace) = &mut entry.schedule.last_run_trace {
                        trace.note("Колонка подтвердила штатный звонок");
                    }
                    entry.schedule.status = "ringing".into();
                    entry.schedule.last_error = None;
                } else if entry.schedule.status == "ringing" {
                    // A native stop is authoritative. A pre-ring state after an
                    // add is not: it arrives before the native trigger time.
                    entry.schedule.active_run_id = None;
                    entry.schedule.ringing_until = None;
                    entry.schedule.status = "stopped".into();
                    entry.schedule.last_error = None;
                    doc.cleanup.push(Cleanup {
                        duid: duid.to_owned(),
                        run_id: run_id.to_owned(),
                        schedule_id: Some(entry.schedule.id.clone()),
                        music: None,
                        stop_channel: false,
                        claim: None,
                        retry_at: None,
                    });
                }
                entry.schedule.updated_at = stamp(Utc::now());
            }
            Ok(())
        })
        .await
    }

    async fn require_station(&self, duid: &str) -> Result<()> {
        if !self.storage.is_persistent() {
            return Err(ScheduleError::Unavailable);
        }
        let stations = self.storage.list().await.map_err(unavailable)?;
        if stations.iter().any(|station| station.duid == duid) {
            Ok(())
        } else {
            Err(ScheduleError::NotFound)
        }
    }

    async fn read(&self) -> Result<(Value, Document)> {
        if !self.storage.is_persistent() {
            return Err(ScheduleError::Unavailable);
        }
        let value = self
            .storage
            .get_control_value(KEY)
            .await
            .map_err(unavailable)?
            .ok_or(ScheduleError::Unavailable)?;
        let doc: Document = serde_json::from_value(value.clone()).map_err(unavailable)?;
        if doc.version != 1 || doc.entries.len() > MAX_TOTAL {
            return Err(ScheduleError::Unavailable);
        }
        Ok((value, doc))
    }

    async fn change<T>(&self, mut change: impl FnMut(&mut Document) -> Result<T>) -> Result<T> {
        let _guard = self.changes.lock().await;
        for _ in 0..16 {
            let (previous, mut doc) = self.read().await?;
            let result = change(&mut doc)?;
            let unchanged = serde_json::to_value(&doc).map_err(unavailable)?;
            if unchanged == previous {
                return Ok(result);
            }
            doc.revision = doc
                .revision
                .checked_add(1)
                .ok_or(ScheduleError::Unavailable)?;
            let replacement = serde_json::to_value(doc).map_err(unavailable)?;
            if self
                .storage
                .compare_control_value(KEY, &previous, &replacement)
                .await
                .map_err(unavailable)?
            {
                return Ok(result);
            }
        }
        Err(ScheduleError::Conflict(
            "Расписание изменилось. Повторите действие".into(),
        ))
    }
}

fn find_mut<'a>(doc: &'a mut Document, duid: &str, id: &str) -> Result<&'a mut Entry> {
    doc.entries
        .iter_mut()
        .find(|entry| entry.schedule.duid == duid && entry.schedule.id == id)
        .ok_or(ScheduleError::NotFound)
}

fn same_timing(item: &Schedule, input: &Input) -> bool {
    item.rule == input.rule
        && item.kind == input.kind
        && item.time == input.time
        && item.date == input.date
        && item.weekdays == input.weekdays
        && item.timezone == input.timezone
        && item.enabled == input.enabled
}

fn editable(entry: &Entry) -> Result<()> {
    if entry.claim.is_some() {
        return busy();
    }
    if entry.schedule.active_run_id.is_some() {
        return Err(ScheduleError::Conflict("Сначала остановите сигнал".into()));
    }
    Ok(())
}

fn calendar(entry: &Entry) -> Result<()> {
    if entry.schedule.kind == Kind::Timer {
        Err(ScheduleError::Invalid(
            "Для таймера используйте управление таймерами".into(),
        ))
    } else {
        Ok(())
    }
}

fn ensure_capacity(doc: &Document, duid: &str) -> Result<()> {
    if doc.entries.len() >= MAX_TOTAL
        || doc
            .entries
            .iter()
            .filter(|entry| entry.schedule.duid == duid)
            .count()
            >= MAX_STATION
    {
        Err(ScheduleError::Conflict(
            "Достигнут лимит записей расписания".into(),
        ))
    } else {
        Ok(())
    }
}

fn ensure_no_claims(doc: &Document, duid: &str) -> Result<()> {
    if doc
        .entries
        .iter()
        .any(|entry| entry.schedule.duid == duid && entry.claim.is_some())
    {
        busy()
    } else {
        Ok(())
    }
}

fn busy<T>() -> Result<T> {
    Err(ScheduleError::Conflict(
        "Команда уже отправляется колонке. Повторите действие через несколько секунд".into(),
    ))
}

#[derive(Hash, PartialEq, Eq)]
enum AlarmChannel {
    All,
    Native,
    Music(String),
}

impl AlarmChannel {
    /// Called for an active occurrence; a music provider addresses it by its run ID.
    fn of(item: &Schedule) -> Self {
        match (&item.active_run_id, item.active_music) {
            (Some(run_id), Some(_)) => Self::Music(run_id.clone()),
            _ => Self::Native,
        }
    }
}

fn retire(
    doc: &mut Document,
    duid: &str,
    channel: AlarmChannel,
    status: &str,
    now: chrono::DateTime<Utc>,
) {
    for entry in doc.entries.iter_mut().filter(|entry| {
        entry.schedule.duid == duid
            && match &channel {
                AlarmChannel::All => true,
                AlarmChannel::Native => entry.schedule.active_music.is_none(),
                AlarmChannel::Music(id) => entry.schedule.active_run_id.as_ref() == Some(id),
            }
    }) {
        if let Some(run_id) = entry.schedule.active_run_id.take() {
            let music = entry.schedule.active_music.take();
            if !doc
                .cleanup
                .iter()
                .any(|cleanup| cleanup.run_id == run_id && cleanup.duid == duid)
            {
                doc.cleanup.push(Cleanup {
                    duid: duid.to_owned(),
                    run_id,
                    schedule_id: Some(entry.schedule.id.clone()),
                    music,
                    stop_channel: true,
                    claim: None,
                    retry_at: None,
                });
            }
            entry.schedule.ringing_until = None;
            entry.schedule.status = status.into();
            entry.schedule.last_error = Some(PENDING_STOP.into());
            entry.schedule.updated_at = stamp(now);
        }
    }
}

fn unavailable(error: impl std::fmt::Display) -> ScheduleError {
    tracing::warn!("schedule storage operation failed: {error}");
    ScheduleError::Unavailable
}
