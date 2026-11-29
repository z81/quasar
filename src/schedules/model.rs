use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Alarm,
    Reminder,
    Timer,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MusicSource {
    Generated,
    Spotify,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleMusic {
    pub source: MusicSource,
    pub track_id: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AlarmVolume {
    pub start: u8,
    pub target: u8,
    pub ramp_seconds: u16,
}

impl AlarmVolume {
    pub fn validate(self) -> Result<()> {
        if self.target > 100 || self.start > self.target || self.ramp_seconds > 300 {
            return Err(ScheduleError::Invalid(
                "Громкость должна нарастать в пределах 0–100%, длительность — от 0 до 300 секунд"
                    .into(),
            ));
        }
        Ok(())
    }
}

impl Kind {
    pub fn rings(self) -> bool {
        matches!(self, Self::Alarm | Self::Timer)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTimer {
    #[serde(default = "timer_title")]
    pub title: String,
    pub duration_seconds: u32,
}

fn timer_title() -> String {
    "Таймер".into()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rule {
    Shifts {
        start: String,
        work_days: u8,
        rest_days: u8,
    },
    Meetings {
        source: String,
        entity_id: String,
        before_minutes: u16,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RunTrace {
    pub due_at: String,
    pub run_id: Option<String>,
    pub events: Vec<TraceEvent>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TraceEvent {
    pub at: String,
    pub message: String,
}

impl RunTrace {
    pub(super) fn note(&mut self, message: &str) {
        if !self.events.iter().any(|step| step.message == message) {
            self.events.push(TraceEvent {
                at: super::time::stamp(chrono::Utc::now()),
                message: message.to_owned(),
            });
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub kind: Kind,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<ScheduleMusic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<AlarmVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub weekdays: Vec<u8>,
    pub timezone: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Schedule {
    pub id: String,
    pub duid: String,
    pub kind: Kind,
    pub title: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<ScheduleMusic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<AlarmVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<Rule>,
    #[serde(default)]
    pub time: String,
    pub date: Option<String>,
    pub weekdays: Vec<u8>,
    pub timezone: String,
    pub enabled: bool,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_trace: Option<RunTrace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upcoming: Vec<String>,
    pub status: String,
    pub last_error: Option<String>,
    pub active_run_id: Option<String>,
    /// None selects the native channel for an active occurrence, including a fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_music: Option<MusicSource>,
    pub ringing_until: Option<String>,
    pub snoozed_until: Option<String>,
    #[serde(default)]
    pub duration_seconds: Option<u32>,
    #[serde(default)]
    pub remaining_ms: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

impl Schedule {
    pub(super) fn input(&self) -> Input {
        Input {
            kind: self.kind,
            title: self.title.clone(),
            text: self.text.clone(),
            music: self.music.clone(),
            volume: self.volume,
            rule: self.rule.clone(),
            time: self.time.clone(),
            date: self.date.clone(),
            weekdays: self.weekdays.clone(),
            timezone: self.timezone.clone(),
            enabled: self.enabled,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    #[error("{0}")]
    Invalid(String),
    #[error("Запись расписания не найдена")]
    NotFound,
    #[error("{0}")]
    Conflict(String),
    #[error("Хранилище расписания временно недоступно")]
    Unavailable,
}

impl ScheduleError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::Invalid(_) => 400,
            Self::NotFound => 404,
            Self::Conflict(_) => 409,
            Self::Unavailable => 503,
        }
    }
}

pub type Result<T> = std::result::Result<T, ScheduleError>;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Claim {
    pub token: String,
    pub started_at: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Entry {
    #[serde(flatten)]
    pub schedule: Schedule,
    pub regular_next_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meetings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consumed_meeting_days: Vec<String>,
    pub claim: Option<Claim>,
}

impl Entry {
    pub(super) fn trace(&mut self, due: chrono::DateTime<chrono::Utc>) -> &mut RunTrace {
        let due_at = super::time::stamp(due);
        if self
            .schedule
            .last_run_trace
            .as_ref()
            .is_none_or(|r| r.due_at != due_at)
        {
            self.schedule.last_run_trace = Some(RunTrace {
                due_at,
                run_id: None,
                events: Vec::new(),
            });
        }
        self.schedule.last_run_trace.as_mut().unwrap()
    }

    pub(super) fn consume_meeting(&mut self, due: chrono::DateTime<chrono::Utc>) -> Result<()> {
        if let Some(Rule::Meetings { before_minutes, .. }) = &self.schedule.rule {
            let zone = self
                .schedule
                .timezone
                .parse::<chrono_tz::Tz>()
                .map_err(|_| ScheduleError::Unavailable)?;
            let day = (due + chrono::Duration::minutes(i64::from(*before_minutes)))
                .with_timezone(&zone)
                .date_naive()
                .to_string();
            let oldest = (chrono::Utc::now() - chrono::Duration::days(3))
                .with_timezone(&zone)
                .date_naive()
                .to_string();
            self.consumed_meeting_days
                .retain(|existing| *existing >= oldest);
            if !self.consumed_meeting_days.contains(&day) {
                self.consumed_meeting_days.push(day);
            }
        }
        Ok(())
    }

    pub fn refresh_next(&mut self) {
        self.schedule.next_run_at = if self.schedule.enabled {
            self.regular_next_at
                .iter()
                .filter(|_| self.schedule.calendar_error.is_none())
                .chain(self.schedule.snoozed_until.iter())
                .min()
                .cloned()
        } else {
            None
        };
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Cleanup {
    pub duid: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<MusicSource>,
    pub stop_channel: bool,
    pub claim: Option<Claim>,
    pub retry_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct VolumeBackup {
    pub run_id: String,
    pub previous: u8,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Document {
    pub version: u8,
    pub revision: u64,
    pub entries: Vec<Entry>,
    pub cleanup: Vec<Cleanup>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub volumes: std::collections::BTreeMap<String, VolumeBackup>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            version: 1,
            revision: 0,
            entries: Vec::new(),
            cleanup: Vec::new(),
            volumes: Default::default(),
        }
    }
}
