use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use futures_util::{stream, StreamExt};

use super::{
    model::Entry,
    time::{next, parse_stamp, stamp, validate},
    Input, Result, Rule, ScheduleError, Scheduler,
};

#[derive(Clone, serde::Serialize)]
pub struct CalendarChoice {
    pub source: String,
    pub entity_id: String,
    pub name: String,
}

pub(super) fn meeting_times(
    timezone: &str,
    before_minutes: u16,
    starts: &[DateTime<Utc>],
    consumed: &[String],
) -> Result<Vec<String>> {
    let zone = timezone
        .parse::<chrono_tz::Tz>()
        .map_err(|_| ScheduleError::Unavailable)?;
    let mut first = BTreeMap::new();
    for start in starts {
        let day = start.with_timezone(&zone).date_naive();
        if !consumed.contains(&day.to_string()) {
            first
                .entry(day)
                .and_modify(|time: &mut DateTime<Utc>| *time = (*time).min(*start))
                .or_insert(*start);
        }
    }
    Ok(first
        .values()
        .map(|v| stamp(*v - Duration::minutes(i64::from(before_minutes))))
        .collect())
}

fn next_time(input: &Input, meetings: &[String], after: DateTime<Utc>) -> Result<Option<String>> {
    if matches!(input.rule, Some(Rule::Meetings { .. })) {
        let after = stamp(after);
        Ok(meetings.iter().find(|at| *at > &after).cloned())
    } else {
        next(input, after)
    }
}

fn upcoming(input: &Input, meetings: &[String], first: Option<String>) -> Result<Vec<String>> {
    let mut times = vec![];
    let mut at = first;
    while let Some(time) = at {
        let after = parse_stamp(&time)?;
        times.push(time);
        if times.len() == 5 {
            break;
        }
        at = next_time(input, meetings, after)?;
    }
    Ok(times)
}

impl Entry {
    pub(super) fn next_regular(&self, after: DateTime<Utc>) -> Result<Option<String>> {
        next_time(&self.schedule.input(), &self.meetings, after)
    }
    pub(super) fn upcoming(&self) -> Result<Vec<String>> {
        if !self.schedule.enabled {
            return Ok(vec![]);
        }
        if self.schedule.calendar_error.is_some() {
            return Ok(self.schedule.snoozed_until.iter().cloned().collect());
        }
        let mut times = upcoming(
            &self.schedule.input(),
            &self.meetings,
            self.regular_next_at.clone(),
        )?;
        if let Some(at) = &self.schedule.snoozed_until {
            times.push(at.clone());
            times.sort();
            times.dedup();
            times.truncate(5);
        }
        Ok(times)
    }
}

impl Scheduler {
    pub(super) async fn calendar_window(
        &self,
        source: &str,
        entity_id: &str,
    ) -> Result<Vec<DateTime<Utc>>> {
        tokio::time::timeout(
            std::time::Duration::from_secs(12),
            self.delivery.meetings(source, entity_id),
        )
        .await
        .map_err(|_| ScheduleError::Conflict("Календарь Home Assistant не ответил вовремя".into()))?
        .map_err(|_| {
            ScheduleError::Conflict(
                "Проверьте доступность календаря и его публикацию в Assist".into(),
            )
        })
    }

    pub async fn calendars(&self, duid: &str) -> Result<Vec<CalendarChoice>> {
        self.require_station(duid).await?;
        self.delivery.calendars().await.map_err(super::unavailable)
    }

    pub(super) async fn prepare(
        &self,
        input: Input,
        now: DateTime<Utc>,
    ) -> Result<(Input, Option<String>, Vec<String>)> {
        let (input, mut next) = validate(input, now)?;
        let mut meetings = vec![];
        if let Some(Rule::Meetings {
            source,
            entity_id,
            before_minutes,
        }) = &input.rule
        {
            let starts = self.calendar_window(source, entity_id).await?;
            meetings = meeting_times(&input.timezone, *before_minutes, &starts, &[])?;
            if input.enabled {
                next = next_time(&input, &meetings, now)?;
            }
        }
        Ok((input, next, meetings))
    }

    pub async fn preview_times(&self, duid: &str, mut input: Input) -> Result<Vec<String>> {
        self.require_station(duid).await?;
        input.enabled = true;
        let (input, first, meetings) = self.prepare(input, Utc::now()).await?;
        upcoming(&input, &meetings, first)
    }

    pub(super) async fn refresh_calendars(&self) -> Result<()> {
        let (_, doc) = self.read().await?;
        let sources: BTreeSet<_> = doc
            .entries
            .iter()
            .filter(|entry| entry.schedule.enabled)
            .filter_map(|entry| {
                if let Some(Rule::Meetings {
                    source, entity_id, ..
                }) = &entry.schedule.rule
                {
                    Some((source.clone(), entity_id.clone()))
                } else {
                    None
                }
            })
            .collect();
        let mut windows = stream::iter(sources)
            .map(|(source, entity_id)| async move {
                let starts = self.calendar_window(&source, &entity_id).await;
                (source, entity_id, starts)
            })
            .buffer_unordered(4);
        while let Some((source, entity_id, starts)) = windows.next().await {
            self.change(|doc| {
                let now = Utc::now();
                for entry in &mut doc.entries {
                    let Some(Rule::Meetings {
                        source: current,
                        entity_id: id,
                        before_minutes,
                    }) = &entry.schedule.rule
                    else {
                        continue;
                    };
                    if !entry.schedule.enabled || *current != source || *id != entity_id {
                        continue;
                    }
                    let starts = match &starts {
                        Ok(starts) => starts,
                        Err(cause) => {
                            entry.schedule.calendar_error = Some(cause.to_string());
                            if let Some(due) = entry.regular_next_at.as_deref().map(parse_stamp).transpose()?.filter(|at| *at <= now) {
                                entry.trace(due).note("Календарь недоступен, встреча не подтверждена");
                                if now - due > Duration::minutes(5) {
                                    entry.trace(due).note("Истекли пять минут ожидания календаря. Команда не отправлена");
                                    entry.schedule.last_run_at = Some(stamp(due));
                                    entry.schedule.status = "missed".into();
                                    entry.schedule.last_error = Some("Календарь не подтвердил встречу вовремя".into());
                                    entry.consume_meeting(due)?;
                                    entry.regular_next_at = entry.next_regular(now)?;
                                }
                            }
                            entry.refresh_next();
                            continue;
                        }
                    };
                    let meetings = meeting_times(&entry.schedule.timezone,*before_minutes,starts,&entry.consumed_meeting_days)?;
                    entry.schedule.calendar_error = None;
                    // Keep a still-valid outstanding occurrence so the delivery worker
                    // can apply its normal off-line grace period and missed diagnostics.
                    let due = entry
                        .regular_next_at
                        .as_ref()
                        .filter(|at| meetings.contains(at) && **at <= stamp(now))
                        .cloned();
                    entry.meetings = meetings;
                    entry.regular_next_at = match due {
                        Some(at) => Some(at),
                        None => entry.next_regular(now)?,
                    };
                    entry.refresh_next();
                }
                Ok(())
            })
            .await?;
        }
        Ok(())
    }
}
