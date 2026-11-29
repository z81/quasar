use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveTime, SecondsFormat, TimeZone, Utc,
};
use chrono_tz::Tz;

use super::{Input, Kind, MusicSource, Result, ScheduleError, ScheduleMusic};

pub(super) fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(super) fn stamp_millis(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) fn parse_stamp(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| ScheduleError::Unavailable)
}

pub(super) fn validate(mut input: Input, now: DateTime<Utc>) -> Result<(Input, Option<String>)> {
    if input.kind == Kind::Timer {
        return invalid("Для таймера используйте управление таймерами");
    }
    input.title = input.title.trim().to_owned();
    if input.title.is_empty() {
        input.title = match input.kind {
            Kind::Alarm => "Будильник",
            Kind::Reminder => "Напоминание",
            Kind::Timer => "Таймер",
        }
        .to_owned();
    }
    if input.title.chars().count() > 120 || input.title.chars().any(char::is_control) {
        return invalid("Название должно содержать не больше 120 символов без переносов строк");
    }
    input.text = input.text.trim().to_owned();
    if input.kind == Kind::Reminder && (input.text.is_empty() || input.text.chars().count() > 1000)
    {
        return invalid("Текст напоминания: от 1 до 1000 символов");
    }
    if input
        .text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return invalid("Текст содержит недопустимые управляющие символы");
    }
    if input.kind == Kind::Alarm {
        input.text.clear();
    }
    if let Some(music) = &mut input.music {
        validate_music(music)?;
    }
    if let Some(volume) = input.volume {
        if input.kind != Kind::Alarm {
            return invalid("Громкость пробуждения доступна только для будильников");
        }
        volume.validate()?;
    }
    input.timezone = input.timezone.trim().to_owned();
    let zone = input.timezone.parse::<Tz>().map_err(|_| {
        ScheduleError::Invalid("Укажите часовой пояс IANA, например Europe/Moscow".into())
    })?;
    if let Some(rule) = &input.rule {
        if input.kind != Kind::Alarm || input.date.is_some() || !input.weekdays.is_empty() {
            return invalid("Укажите один вид повтора для будильника");
        }
        match rule {
            super::Rule::Shifts {
                start,
                work_days,
                rest_days,
            } => {
                parse_date(start)?;
                if !(1..=31).contains(work_days) || !(1..=31).contains(rest_days) {
                    return invalid("В цикле может быть от 1 до 31 рабочего и выходного дня");
                }
            }
            super::Rule::Meetings {
                source,
                entity_id,
                before_minutes,
            } => {
                if source.trim().is_empty()
                    || source.len() > 128
                    || entity_id.len() > 255
                    || !entity_id.strip_prefix("calendar.").is_some_and(|v| {
                        !v.is_empty()
                            && v.bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                    })
                    || *before_minutes > 1440
                {
                    return invalid(
                        "Выберите календарь Home Assistant и укажите от 0 до 1440 минут до встречи",
                    );
                }
                input.time.clear();
                return Ok((input, None));
            }
        }
    }
    if input.time.len() != 5 {
        return invalid("Укажите время в формате ЧЧ:ММ");
    }
    let time = NaiveTime::parse_from_str(&input.time, "%H:%M")
        .map_err(|_| ScheduleError::Invalid("Некорректное время; ожидается ЧЧ:ММ".into()))?;
    if time.format("%H:%M").to_string() != input.time {
        return invalid("Укажите время в формате ЧЧ:ММ");
    }
    if input.weekdays.iter().any(|day| !(1..=7).contains(day)) {
        return invalid("Дни недели должны быть числами от 1 (понедельник) до 7 (воскресенье)");
    }
    input.weekdays.sort_unstable();
    if input.weekdays.windows(2).any(|days| days[0] == days[1]) {
        return invalid("Дни недели не должны повторяться");
    }
    match (&input.date, input.weekdays.is_empty()) {
        (Some(date), true) => {
            let date = parse_date(date)?;
            let at = resolve(zone, date, time).ok_or_else(|| {
                ScheduleError::Invalid(
                    "В выбранном часовом поясе этого времени нет из-за перевода часов".into(),
                )
            })?;
            if input.enabled && at <= now {
                return invalid("Выберите дату и время в будущем");
            }
        }
        (None, false) => {}
        (None, true) if input.rule.is_some() => {}
        _ => return invalid("Укажите либо дату одного запуска, либо дни недели для повтора"),
    }
    let next = if input.enabled {
        next(&input, now)?
    } else {
        None
    };
    Ok((input, next))
}

pub(crate) fn validate_music(music: &mut ScheduleMusic) -> Result<()> {
    let valid_id = match music.source {
        MusicSource::Generated => {
            music.track_id.len() == 32
                && music
                    .track_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
        MusicSource::Spotify => music
            .track_id
            .strip_prefix("spotify:track:")
            .is_some_and(|id| id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric())),
    };
    if !valid_id {
        return invalid("Некорректный идентификатор музыкального трека");
    }
    music.title = music.title.trim().to_owned();
    if music.title.is_empty()
        || music.title.chars().count() > 512
        || music.title.chars().any(char::is_control)
    {
        return invalid("Название трека должно содержать от 1 до 512 символов без переносов строк");
    }
    Ok(())
}

pub(super) fn next(input: &Input, after: DateTime<Utc>) -> Result<Option<String>> {
    let zone = input
        .timezone
        .parse::<Tz>()
        .map_err(|_| ScheduleError::Unavailable)?;
    let time =
        NaiveTime::parse_from_str(&input.time, "%H:%M").map_err(|_| ScheduleError::Unavailable)?;
    if let Some(date) = &input.date {
        return Ok(resolve(zone, parse_date(date)?, time)
            .filter(|at| *at > after)
            .map(stamp));
    }
    let mut today = after.with_timezone(&zone).date_naive();
    let shifts = if let Some(super::Rule::Shifts {
        start,
        work_days,
        rest_days,
    }) = &input.rule
    {
        let start = parse_date(start)?;
        today = today.max(start);
        Some((
            start,
            i64::from(*work_days),
            i64::from(*work_days) + i64::from(*rest_days),
        ))
    } else {
        None
    };
    // Includes the next same weekday after a DST gap; no minute-by-minute scans.
    for offset in 0..=shifts.map_or(14, |(_, _, length)| 2 * length) {
        let date = today
            .checked_add_signed(Duration::days(offset))
            .ok_or(ScheduleError::Unavailable)?;
        if shifts.map_or_else(
            || {
                input
                    .weekdays
                    .contains(&(date.weekday().number_from_monday() as u8))
            },
            |(start, work, cycle)| (date - start).num_days() % cycle < work,
        ) {
            if let Some(at) = resolve(zone, date, time).filter(|at| *at > after) {
                return Ok(Some(stamp(at)));
            }
        }
    }
    Err(ScheduleError::Invalid(
        "Не удалось найти следующий запуск расписания".into(),
    ))
}

fn parse_date(value: &str) -> Result<NaiveDate> {
    if value.len() != 10 {
        return invalid("Укажите дату в формате ГГГГ-ММ-ДД");
    }
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| ScheduleError::Invalid("Некорректная дата".into()))?;
    if date.format("%Y-%m-%d").to_string() != value || !(1970..=9999).contains(&date.year()) {
        return invalid("Укажите дату в формате ГГГГ-ММ-ДД");
    }
    Ok(date)
}

fn resolve(zone: Tz, date: NaiveDate, time: NaiveTime) -> Option<DateTime<Utc>> {
    match zone.from_local_datetime(&date.and_time(time)) {
        LocalResult::Single(at) => Some(at.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, second) => Some(first.min(second).with_timezone(&Utc)),
        LocalResult::None => None,
    }
}

fn invalid<T>(message: &str) -> Result<T> {
    Err(ScheduleError::Invalid(message.to_owned()))
}
