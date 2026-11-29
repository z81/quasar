use super::super::commands::{page_number, pages, split, Reply, PAGE};
use crate::{
    api::ApiState,
    schedules::{AlarmVolume, CalendarChoice, Kind, Rule, Schedule},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use sha2::{Digest, Sha256};

fn format_date(at: &str, zone: &str) -> String {
    match (DateTime::parse_from_rfc3339(at), zone.parse::<Tz>()) {
        (Ok(at), Ok(zone)) => at
            .with_timezone(&zone)
            .format("%d.%m.%Y · %H:%M")
            .to_string(),
        _ => at.to_owned(),
    }
}
fn calendar_key(c: &CalendarChoice) -> String {
    let mut hash = Sha256::new();
    hash.update(c.source.as_bytes());
    hash.update([0]);
    hash.update(c.entity_id.as_bytes());
    URL_SAFE_NO_PAD.encode(&hash.finalize()[..8])
}

pub(super) fn buttons(r: &mut Reply, item: &Schedule, key: &str) {
    r.row(&[
        ("Ближайшие срабатывания", &format!("/ev next {key}")),
        ("Расписание", &format!("/ev when {key}")),
    ]);
    if item.kind == Kind::Alarm {
        r.row(&[("Громкость пробуждения", &format!("/ev ramp {key}"))]);
    }
    if item.music.is_some() {
        r.row(&[("▶ Прослушать 5 секунд", &format!("/ev listen {key}"))]);
    }
}

pub(super) async fn handle(
    api: &ApiState,
    item: &Schedule,
    key: &str,
    action: &str,
    args: &str,
) -> Result<Reply, String> {
    let duid = &item.duid;
    let id = &item.id;
    let mut r = match action {
        "next" => {
            let mut r = Reply::new(format!(
                "Ближайшие срабатывания · {} ({})",
                item.title, item.timezone
            ));
            for at in &item.upcoming {
                r.text
                    .push_str(&format!("\n{}", format_date(at, &item.timezone)));
            }
            if let Some(cause) = item.calendar_error.as_ref() {
                r.text.push_str(&format!("\nКалендарь: {cause}"));
            }
            if item.upcoming.is_empty() {
                r.text.push_str(if item.enabled {
                    "\nЗапланированных срабатываний пока нет."
                } else {
                    "\nВыключено."
                });
            }
            if item.kind == Kind::Alarm
                && item.enabled
                && item.calendar_error.is_none()
                && item.snoozed_until.is_none()
                && item.active_run_id.is_none()
                && (!item.weekdays.is_empty() || item.rule.is_some())
            {
                if let Some(at) = item
                    .next_run_at
                    .as_deref()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                {
                    r.row(&[(
                        "Пропустить ближайшее",
                        &format!("/ev skip {key} {}", at.timestamp()),
                    )]);
                }
            }
            if let Some(trace) = item.last_run_trace.as_ref() {
                r.text.push_str(&format!(
                    "\n\nПоследнее срабатывание · {}",
                    format_date(&trace.due_at, &item.timezone)
                ));
                for step in &trace.events {
                    r.text.push_str(&format!("\n{}", step.message));
                }
            }
            r
        }
        "skip" => {
            let at = args
                .parse::<i64>()
                .ok()
                .and_then(|t| DateTime::<Utc>::from_timestamp(t, 0))
                .ok_or("Откройте список ближайших срабатываний.")?;
            api.schedules
                .skip_next(duid, id, &at.to_rfc3339_opts(SecondsFormat::Secs, true))
                .await
                .map_err(|e| e.to_string())?;
            Reply::new("Ближайшее срабатывание пропущено.")
        }
        "listen" => {
            let track = item
                .music
                .clone()
                .ok_or("Сначала выберите трек из Spotify или своей музыки.")?;
            if !api.registry.is_connected(duid) {
                return Err("Колонка не подключена.".into());
            }
            let registry = api.registry.clone();
            let ctx = api.runtime.snapshot();
            let scheduler = api.schedules.clone();
            let duid = duid.clone();
            let volume = item.volume;
            // Stop the scoped preview and restore volume even if the bot is disabled mid-request.
            tokio::spawn(async move {
                scheduler
                    .preview(&registry, &ctx.remote, &duid, track, volume)
                    .await
            })
            .await
            .map_err(|_| "Прослушивание прервано.")?
            .map_err(|e| e.to_string())?;
            Reply::new("Пятисекундное прослушивание завершено.")
        }
        "when" => {
            let time = if item.time.is_empty() {
                "07:30"
            } else {
                &item.time
            };
            let day = item
                .timezone
                .parse::<Tz>()
                .ok()
                .and_then(|zone| Utc::now().with_timezone(&zone).date_naive().succ_opt())
                .ok_or("Неизвестный часовой пояс расписания.")?;
            let current = match &item.rule {
                Some(Rule::Shifts {
                    start,
                    work_days,
                    rest_days,
                }) => format!("по сменам {work_days}/{rest_days} с {start}"),
                Some(Rule::Meetings {
                    entity_id,
                    before_minutes,
                    ..
                }) => format!("за {before_minutes} мин до встречи · {entity_id}"),
                None if !item.weekdays.is_empty() => format!(
                    "дни недели {}",
                    item.weekdays
                        .iter()
                        .map(|n| n.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                None => item.date.clone().unwrap_or_default(),
            };
            let mut r=Reply::new(format!("Расписание · {current} {} ({})\nРазово: /ev date {key} {time} {day}\nПо дням: /ev days {key} {time} 1,3,5 (1 — понедельник)",item.time,item.timezone));
            r.row(&[
                ("Будни", &format!("/ev week {key} {time}")),
                ("Каждый день", &format!("/ev daily {key} {time}")),
            ]);
            if item.kind == Kind::Alarm {
                r.text.push_str(&format!("\nПо сменам: /ev shift {key} {time} {day} 2/2 (начало цикла, рабочие/выходные дни)"));
                r.row(&[("До первой встречи", &format!("/ev cals {key}"))]);
            }
            r
        }
        "date" | "days" | "week" | "daily" | "shift" | "mc" => {
            let mut target = item.input();
            target.date = None;
            target.weekdays.clear();
            target.rule = None;
            let (time, rule) = split(args);
            target.time = time.into();
            match action {
                "date" => target.date = Some(rule.into()),
                "daily" => target.weekdays = (1..=7).collect(),
                "week" => target.weekdays = (1..=5).collect(),
                "days" => {
                    target.weekdays = rule
                        .split(',')
                        .map(|s| {
                            s.trim()
                                .parse::<u8>()
                                .map_err(|_| "Укажите дни числами от 1 до 7 через запятую.")
                        })
                        .collect::<Result<_, _>>()?;
                }
                "shift" => {
                    let (start, cycle) = split(rule);
                    let (work, rest) =
                        cycle.split_once('/').ok_or("Укажите цикл, например 2/2.")?;
                    target.rule = Some(Rule::Shifts {
                        start: start.into(),
                        work_days: work
                            .parse()
                            .map_err(|_| "Укажите количество рабочих дней.")?,
                        rest_days: rest
                            .parse()
                            .map_err(|_| "Укажите количество выходных дней.")?,
                    });
                }
                "mc" => {
                    if item.kind != Kind::Alarm {
                        return Err("Привязка к встрече доступна для будильников.".into());
                    }
                    let calendar = api
                        .schedules
                        .calendars(duid)
                        .await
                        .map_err(|e| e.to_string())?
                        .into_iter()
                        .find(|c| calendar_key(c) == time)
                        .ok_or("Календарь больше недоступен.")?;
                    target.rule = Some(Rule::Meetings {
                        source: calendar.source,
                        entity_id: calendar.entity_id,
                        before_minutes: rule
                            .parse()
                            .map_err(|_| "Укажите целое число минут до первой встречи.")?,
                    });
                    target.time.clear();
                }
                _ => unreachable!(),
            }
            let saved = api
                .schedules
                .update_recurrence(item, target)
                .await
                .map_err(|e| e.to_string())?;
            Reply::new(format!(
                "Расписание сохранено.\n{}",
                super::super::commands::schedule_line(&saved)
            ))
        }
        "cals" if item.kind == Kind::Alarm => {
            let list = api
                .schedules
                .calendars(duid)
                .await
                .map_err(|e| e.to_string())?;
            let index = page_number(args, list.len()).ok_or("Выберите страницу заново.")?;
            let mut r = Reply::new(if list.is_empty() {
                "Home Assistant не вернул доступных календарей."
            } else {
                "Выберите календарь первой встречи"
            });
            for c in list.iter().skip(index * PAGE).take(PAGE) {
                r.row(&[(&c.name, &format!("/ev cal {key} {}", calendar_key(c)))]);
            }
            pages(&mut r, &format!("/ev cals {key}"), index, list.len());
            r
        }
        "cal" if item.kind == Kind::Alarm => {
            let list = api
                .schedules
                .calendars(duid)
                .await
                .map_err(|e| e.to_string())?;
            let selected = list
                .iter()
                .find(|c| calendar_key(c) == args)
                .ok_or("Календарь больше недоступен.")?;
            let mut r=Reply::new(format!("{} · за сколько минут до первой встречи звонить?\nСвоё время: /ev mc {key} {args} 45",selected.name));
            let row =
                [15, 30, 60].map(|n| (format!("{n} мин"), format!("/ev mc {key} {args} {n}")));
            r.keyboard.push(row.into());
            r
        }
        "ramp" if item.kind == Kind::Alarm => {
            if args.is_empty() {
                let current = item.volume.map_or(
                    "Обычная громкость колонки".into(),
                    |v| format!("{}% → {}% за {} с", v.start, v.target, v.ramp_seconds),
                );
                let mut r = Reply::new(format!(
                    "{current}\nНачало %, цель %, секунды: /ev ramp {key} 10 45 90"
                ));
                r.row(&[
                    ("10% → 45% · 90 с", &format!("/ev ramp {key} 10 45 90")),
                    ("Обычная", &format!("/ev ramp {key} off")),
                ]);
                r
            } else {
                let volume = if args == "off" {
                    None
                } else {
                    let (start, rest) = split(args);
                    let (target, seconds) = split(rest);
                    Some(AlarmVolume {
                        start: start
                            .parse()
                            .map_err(|_| "Начальная громкость — целое число процентов.")?,
                        target: target
                            .parse()
                            .map_err(|_| "Укажите итоговую громкость в процентах.")?,
                        ramp_seconds: seconds
                            .parse()
                            .map_err(|_| "Укажите длительность нарастания в секундах.")?,
                    })
                };
                api.schedules
                    .set_volume(duid, id, volume)
                    .await
                    .map_err(|e| e.to_string())?;
                Reply::new("Громкость пробуждения сохранена.")
            }
        }
        _ => return Err("Откройте запись расписания заново.".into()),
    };
    r.row(&[("‹ К записи", &format!("/ev show {key}"))]);
    Ok(r)
}
