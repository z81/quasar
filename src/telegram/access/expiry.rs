use chrono::{DateTime, Days, Duration, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Term {
    #[default]
    Keep,
    Evening,
    Day,
    Unlimited,
}

impl Term {
    pub(super) fn until(self, previous: Option<i64>, zone: Tz, now: DateTime<Utc>) -> Option<i64> {
        match self {
            Self::Keep => previous,
            Self::Day => Some((now + Duration::hours(24)).timestamp()),
            Self::Unlimited => None,
            Self::Evening => {
                let local = now.with_timezone(&zone);
                let today = local.date_naive().and_hms_opt(23, 0, 0).unwrap();
                let stop = if today <= local.naive_local() {
                    today + Days::new(1)
                } else {
                    today
                };
                // In zones which skip 23:00, use the next real local minute.
                zone.from_local_datetime(&stop)
                    .earliest()
                    .or_else(|| chrono_tz::GapInfo::new(&stop, &zone)?.end)
                    .map(|at| at.timestamp())
                    .or(Some(now.timestamp()))
            }
        }
    }
}

pub(super) fn label(until: Option<i64>, zone: Tz) -> String {
    until
        .and_then(|ts| DateTime::<Utc>::from_timestamp(ts, 0))
        .map(|at| {
            format!(
                "до {} ({zone})",
                at.with_timezone(&zone).format("%d.%m.%Y %H:%M")
            )
        })
        .unwrap_or_else(|| "бессрочно".into())
}
