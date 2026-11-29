//! Opt-in notifications for the paired owner, addressed to a specific occurrence or audio file.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    commands::{station_key, Reply},
    Controller, Settings,
};
use crate::{schedules::Kind, stations::StationSummary};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Event {
    Alarms,
    Timers,
    Music,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Preferences {
    // The activation time excludes old bridge entries and already-ringing alarms.
    alarms: Option<i64>,
    timers: Option<i64>,
    music: Option<i64>,
    pub(super) home: super::home_notices::Rules,
    seen: BTreeMap<String, i64>,
    retry_at: i64,
}

impl Preferences {
    pub fn view(&self) -> Value {
        json!({"alarms":self.alarms.is_some(), "timers":self.timers.is_some(), "music":self.music.is_some()})
    }

    fn since(&self, event: Event) -> Option<i64> {
        match event {
            Event::Alarms => self.alarms,
            Event::Timers => self.timers,
            Event::Music => self.music,
        }
    }

    pub fn set(&mut self, event: Event, enabled: bool) {
        let slot = match event {
            Event::Alarms => &mut self.alarms,
            Event::Timers => &mut self.timers,
            Event::Music => &mut self.music,
        };
        if enabled != slot.is_some() {
            *slot = enabled.then(|| Utc::now().timestamp_millis());
        }
    }

    pub fn resume(&mut self) {
        self.home.resume();
        for active in [&mut self.alarms, &mut self.timers, &mut self.music]
            .into_iter()
            .flatten()
        {
            *active = Utc::now().timestamp_millis();
        }
    }

    fn accepts(&self, notice: &Notice) -> bool {
        Utc::now().timestamp_millis() >= self.retry_at
            && self
                .since(notice.event)
                .is_some_and(|since| notice.at >= since)
            && notice.at >= Utc::now().timestamp_millis() - MAX_AGE_MS
            && !self.seen.contains_key(&notice.id)
    }
}

const MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;

struct Notice {
    event: Event,
    id: String,
    at: i64,
    schedule: Option<(String, String)>,
    reply: Reply,
}

fn timestamp(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.timestamp_millis())
}

pub(super) async fn run(ctx: Arc<Controller>) {
    tokio::join!(watch(&ctx, false), watch(&ctx, true), super::home_notices::watch(&ctx));
}

async fn watch(ctx: &Controller, music: bool) {
    loop {
        let mut delay = 30;
        let changed = ctx.notifications_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if let Ok((_, s)) = ctx.read().await {
            if let Some(owner) = s.chat.filter(|_| s.enabled) {
                if music && s.notifications.music.is_some() {
                    delay = 8;
                    scan_music(ctx, &s, owner).await;
                } else if !music
                    && (s.notifications.alarms.is_some() || s.notifications.timers.is_some())
                {
                    delay = 3;
                    scan_rings(ctx, &s, owner).await;
                }
            }
        }
        tokio::select! {
            _ = &mut changed => {},
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
        }
    }
}

async fn scan_music(ctx: &Controller, settings: &Settings, owner: i64) {
    let Ok(stations) = ctx.api.storage.list().await else {
        return;
    };
    let snapshots = stream::iter(stations)
        .map(|station| async move {
            let status = crate::generated_music::invoke(
                &ctx.api,
                &station.duid,
                "generated_music_status",
                json!({"recent_generations":true}),
            )
            .await
            .ok();
            (station, status)
        })
        .buffer_unordered(4);
    tokio::pin!(snapshots);
    while let Some((station, status)) = snapshots.next().await {
        let Some(status) = status else { continue };
        for row in status["recent_generations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(notice) =
                music_notice(&station, row).filter(|n| settings.notifications.accepts(n))
            {
                deliver(ctx, owner, &settings.epoch, notice).await;
            }
        }
    }
}

async fn scan_rings(ctx: &Controller, settings: &Settings, owner: i64) {
    let Ok(items) = ctx.api.schedules.active_rings().await else {
        return;
    };
    if items.is_empty() {
        return;
    }
    let Ok(stations) = ctx.api.storage.list().await else {
        return;
    };
    for item in items {
        let Some(station) = stations.iter().find(|s| s.duid == item.duid) else {
            continue;
        };
        if let Some(notice) =
            ringing_notice(station, &item).filter(|n| settings.notifications.accepts(n))
        {
            deliver(ctx, owner, &settings.epoch, notice).await;
        }
    }
}

fn ringing_notice(station: &StationSummary, item: &crate::schedules::Schedule) -> Option<Notice> {
    let run = item.active_run_id.as_deref()?;
    let at = timestamp(item.last_run_at.as_deref()?)?;
    let (event, label) = match item.kind {
        Kind::Alarm => (Event::Alarms, "Будильник"),
        Kind::Timer => (Event::Timers, "Таймер"),
        Kind::Reminder => return None,
    };
    let key = station_key(station);
    let mut reply = Reply::new(format!(
        "{label} сработал · {}\n{}",
        station.name, item.title
    ));
    let mut row = vec![("Остановить".into(), format!("!{key} /silence {run}"))];
    if item.kind == Kind::Alarm {
        row.push(("Ещё 10 минут".into(), format!("!{key} /snooze {run}")));
    }
    reply.keyboard.push(row);
    Some(Notice {
        event,
        at,
        id: format!("ring:{run}"),
        schedule: Some((station.duid.clone(), item.id.clone())),
        reply,
    })
}

fn music_notice(station: &StationSummary, row: &Value) -> Option<Notice> {
    let id = row["id"].as_str()?;
    let track = super::media::item_key(id)?;
    let at = timestamp(row["ready_at"].as_str()?)?;
    let key = station_key(station);
    let prompt: String = row["prompt"].as_str()?.chars().take(250).collect();
    let mut reply = Reply::new(format!("Трек готов · {}\n{prompt}", station.name));
    reply.keyboard.push(vec![
        (
            "Послушать".into(),
            format!("!{key} /music ai listen {track}"),
        ),
        (
            "Сохранить".into(),
            format!("!{key} /music ai collect {track}"),
        ),
    ]);
    Some(Notice {
        event: Event::Music,
        at,
        id: format!("music:{key}:{id}"),
        schedule: None,
        reply,
    })
}

async fn deliver(ctx: &Controller, owner: i64, epoch: &str, notice: Notice) {
    let _guard = ctx.edits.lock().await;
    let Ok((old, mut settings)) = ctx.read().await else {
        return;
    };
    if !settings.enabled
        || settings.chat != Some(owner)
        || settings.epoch != epoch
        || !settings.notifications.accepts(&notice)
    {
        return;
    }
    if let Some((duid, id)) = &notice.schedule {
        let Ok(item) = ctx.api.schedules.item(duid, id).await else {
            return;
        };
        if item.active_run_id.as_deref() != notice.id.strip_prefix("ring:")
            || !matches!(item.status.as_str(), "sent" | "ringing")
            || !item
                .ringing_until
                .as_deref()
                .and_then(timestamp)
                .is_some_and(|end| end > Utc::now().timestamp_millis())
        {
            return;
        }
    }
    let cutoff = Utc::now().timestamp_millis() - MAX_AGE_MS;
    settings.notifications.seen.retain(|_, at| *at >= cutoff);
    // Telegram sendMessage has no idempotency key. Claim before sending so a restart or an
    // ambiguous transport error cannot deliver a second actionable message for this event.
    settings
        .notifications
        .seen
        .insert(notice.id.clone(), notice.at);
    if ctx.store(&old, &settings).await.is_err() {
        return;
    }
    if let Err(error) = ctx.bot.send(&settings.token, owner, notice.reply).await {
        *ctx.issue.lock().unwrap() = Some(error.message);
        if let Some(seconds) = error.rate_limit {
            // An explicit 429 confirms refusal; this event can be safely retried after retry_after.
            let claimed = Some(json!(settings));
            settings.notifications.seen.remove(&notice.id);
            settings.notifications.retry_at = Utc::now().timestamp_millis().saturating_add(
                i64::try_from(seconds)
                    .unwrap_or(i64::MAX)
                    .saturating_mul(1000),
            );
            let _ = ctx.store(&claimed, &settings).await;
        }
    }
}
