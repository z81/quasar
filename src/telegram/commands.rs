//! Commands for an already paired private chat. Buttons bind actions to the station they describe.
use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    api::{self, ApiState},
    connections::StationCommand,
    player, schedule_api,
    schedules::{CreateTimer, Input, Kind, Schedule},
    stations::StationSummary,
};

type Button = (String, String);
pub(super) const PAGE: usize = 8;

pub(super) struct Attachment {
    pub filename: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

pub(super) struct Reply {
    pub attachment: Option<Attachment>,
    pub text: String,
    pub keyboard: Vec<Vec<Button>>,
    /// Only an explicit choice updates the paired chat.
    pub selected: Option<String>,
}

impl Reply {
    pub(super) fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            keyboard: vec![],
            attachment: None,
            selected: None,
        }
    }

    pub(super) fn row(&mut self, buttons: &[(&str, &str)]) {
        self.keyboard.push(
            buttons
                .iter()
                .map(|(label, cmd)| (label.to_string(), cmd.to_string()))
                .collect(),
        );
    }
}

pub(super) const MENU: &[(&str, &str)] = &[
    ("menu", "Открыть пульт"),
    ("station", "Состояние колонки, диагностика, звуки и голоса"),
    ("anim", "Дисплей, кольцо и логотип"),
    ("home", "Комнаты и устройства умного дома"),
    ("music", "Spotify, своя музыка, книги и подкасты"),
    ("scenes", "Запуск сценариев колонки"),
    ("reminders", "Открыть напоминания"),
    (
        "remind",
        "Добавить напоминание, например /remind 19:00 Полить цветы",
    ),
    ("weather", "Погода для выбранной колонки"),
    ("favorites", "Избранные команды пульта"),
    ("history", "История и разбор реплик"),
    ("ask", "Задать вопрос Алисе в чате"),
    ("book", "Добавить аудиокнигу из вложения"),
    ("devices", "Выбрать колонку"),
    ("status", "Узнать, что играет и какая громкость"),
    ("play", "Продолжить музыку"),
    ("pause", "Поставить на паузу"),
    ("stop", "Остановить музыку и генерацию"),
    ("next", "Следующий трек Spotify"),
    ("previous", "Предыдущий трек Spotify"),
    ("volume", "Задать громкость, например /volume 35"),
    (
        "radio",
        "Включить бесконечное AI-радио, например /radio спокойный джаз",
    ),
    (
        "generate",
        "Создать трек, например /generate мелодия на пианино",
    ),
    ("keep", "Сохранить предыдущий фрагмент AI-радио"),
    (
        "timer",
        "Поставить таймер в минутах, например /timer 10 Чай",
    ),
    ("timers", "Посмотреть активные таймеры и остановить сигнал"),
    (
        "alarm",
        "Поставить ближайший разовый будильник, например /alarm 07:30 Подъём",
    ),
    (
        "alarms",
        "Посмотреть будильники, отложить или остановить звонок",
    ),
    (
        "say",
        "Произнести текст на колонке, например /say Доброе утро",
    ),
    ("help", "Справка по командам"),
];

pub(super) fn split(input: &str) -> (&str, &str) {
    input
        .trim()
        .split_once(char::is_whitespace)
        .map_or((input.trim(), ""), |(a, b)| (a, b.trim()))
}

fn station_key(station: &StationSummary) -> String {
    hex::encode(&Sha256::digest(station.duid.as_bytes())[..8])
}

pub(super) fn page_number(input: &str, total: usize) -> Option<usize> {
    let page = if input.is_empty() {
        1
    } else {
        input.parse::<usize>().ok()?
    };
    (1..=total.div_ceil(PAGE).max(1))
        .contains(&page)
        .then(|| page - 1)
}

pub(super) fn pages(reply: &mut Reply, command: &str, page: usize, total: usize) {
    let mut nav = vec![];
    if page > 0 {
        nav.push(("← Назад".into(), format!("{command} {page}")));
    }
    if (page + 1) * PAGE < total {
        nav.push(("Дальше →".into(), format!("{command} {}", page + 2)));
    }
    if !nav.is_empty() {
        reply.keyboard.push(nav);
    }
}

fn devices(
    api: &ApiState,
    stations: &[StationSummary],
    selected: Option<&str>,
    args: &str,
) -> Reply {
    let Some(page) = page_number(args, stations.len()) else {
        return Reply::new("Укажите существующую страницу списка колонок");
    };
    let mut reply = Reply::new("Выберите колонку");
    for (i, station) in stations.iter().enumerate().skip(page * PAGE).take(PAGE) {
        let connection = if api.registry.is_connected(&station.duid) {
            "онлайн"
        } else {
            "офлайн"
        };
        let checked = if selected == Some(&station.duid) {
            "✓ "
        } else {
            ""
        };
        let name: String = station
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(60)
            .collect();
        reply.keyboard.push(vec![(
            format!("{checked}{}. {name} · {connection}", i + 1),
            format!("/device {}", station_key(station)),
        )]);
    }
    pages(&mut reply, "/devices", page, stations.len());
    reply
}

pub(super) async fn handle(
    api: &ApiState,
    automations: &std::sync::Arc<crate::automations::AutomationState>,
    selected: Option<&str>,
    text: &str,
    upload: Option<super::bot::BookUpload<'_>>,
) -> Reply {
    let (button_station, text) = match text.strip_prefix('~') {
        Some(tagged) => {
            let (key, command) = split(tagged);
            (Some(key), command)
        }
        None => (None, text),
    };
    let (cmd, args) = split(text);
    if matches!(cmd, "/help" | "/start" | "/menu") {
        let lines = MENU
            .iter()
            .map(|(command, description)| format!("/{command} — {description}"))
            .collect::<Vec<_>>();
        let mut reply = if cmd == "/help" {
            Reply::new(lines.join("\n"))
        } else {
            Reply::new("Пульт Quasar")
        };
        reply.row(&[("Музыка", "/music"), ("Дисплей и свет", "/anim")]);
        reply.row(&[("Умный дом", "/home"), ("Сценарии", "/scenes")]);
        reply.row(&[
            ("Таймеры", "/timers"),
            ("Будильники", "/alarms"),
            ("Напоминания", "/reminders"),
        ]);
        reply.row(&[
            ("Погода", "/weather"),
            ("История", "/history"),
            ("Алиса", "/ask"),
        ]);
        reply.row(&[
            ("Колонки", "/devices"),
            ("Диагностика", "/station"),
            ("Плеер", "/status"),
        ]);
        reply.row(&[("Избранное", "/favorites"), ("Справка", "/help")]);
        return reply;
    }
    let mut stations = match api.storage.list().await {
        Ok(stations) => stations,
        Err(_) => return Reply::new("Хранилище колонок временно недоступно"),
    };
    // "all" is a broadcast target in the management API, never an individual station.
    stations.retain(|s| !s.duid.is_empty() && s.duid != "all");
    stations.sort_by(|a, b| a.duid.cmp(&b.duid));
    if stations.is_empty() {
        return Reply::new("В Quasar пока нет зарегистрированных колонок");
    }
    if cmd == "/devices" || cmd == "/device" && args.is_empty() {
        return devices(api, &stations, selected, args);
    }
    if cmd == "/device" {
        let station = stations
            .iter()
            .find(|s| station_key(s) == args)
            .or_else(|| {
                let index = args.parse::<usize>().ok()?.checked_sub(1)?;
                stations.get(index)
            });
        let Some(station) = station else {
            return devices(api, &stations, selected, "");
        };
        let mut reply = Reply::new(format!("Выбрана колонка «{}»", station.name));
        reply.selected = Some(station.duid.clone());
        reply.row(&[("Управление", "/status")]);
        return reply;
    }
    let station = if let Some(id) = selected {
        stations.iter().find(|s| s.duid == id)
    } else if stations.len() == 1 {
        stations.first()
    } else {
        None
    };
    let Some(station) = station else {
        return devices(api, &stations, selected, "");
    };
    let key = station_key(station);
    if button_station.is_some_and(|id| id != key) {
        let mut reply = Reply::new(format!(
            "Сейчас выбрана «{}». Откройте её управление.",
            station.name
        ));
        reply.row(&[("Управление", "/status"), ("Колонки", "/devices")]);
        return reply;
    }
    let saved;
    let (cmd, args) = if cmd == "/fav" {
        let Some(action) = super::favorites::get(api, &station.duid, args).await else {
            return Reply::new("Команда недоступна. Откройте /favorites.");
        };
        saved = action;
        (saved.0, saved.1.as_str())
    } else {
        (cmd, args)
    };
    let result = if cmd == "/book" {
        match upload {
            Some(upload) => upload.import(api, &station.duid, args).await.map(Reply::new),
            None => Ok(Reply::new("Отправьте аудиокнигу файлом с подписью /book Название. Размер файла для Telegram — до 20 МБ.")),
        }
    } else {
        station_command(api, automations, station, cmd, args).await
    };
    let mut reply = match result {
        Ok(reply) => reply,
        Err(message) => Reply::new(message),
    };
    if reply.keyboard.is_empty() {
        reply.row(&[("Управление", "/status"), ("Команды", "/help")]);
    }
    for (_, data) in reply.keyboard.iter_mut().flatten() {
        *data = format!("~{key} {data}");
    }
    reply
}

async fn station_command(
    api: &ApiState,
    automations: &std::sync::Arc<crate::automations::AutomationState>,
    station: &StationSummary,
    cmd: &str,
    args: &str,
) -> Result<Reply, String> {
    let id = &station.duid;
    match cmd {
        "/favorites" => super::favorites::list(api, id, args).await,
        "/station" => super::station::handle(api, station, args).await,
        "/scenes" => super::scenes::handle(automations, station, args).await,
        "/anim" => super::animations::handle(api, station, args).await,
        "/home" => super::home::handle(api, station, args).await,
        "/music" => super::media::handle(api, station, args).await,
        "/ev" => super::events::handle(api, station, args).await,
        "/history" | "/weather" | "/ask" => super::overview::handle(api, station, cmd, args).await,
        "/status" if args.is_empty() => {
            let mut reply = if api.registry.is_connected(id) {
                let status =
                    player::status(&api.registry, &api.runtime.snapshot().remote, id).await;
                let state = match status.state.as_str() {
                    "playing" => "Играет",
                    "paused" => "На паузе",
                    "buffering" => "Загрузка",
                    "stopped" | "idle" | "finished" => "Остановлено",
                    _ => "Нет данных о воспроизведении",
                };
                let generated = status.source.as_deref() == Some("Stable Audio");
                let mut lines = vec![station.name.clone(), state.into()];
                if let Some(source) = status.source {
                    lines.push(source);
                }
                if let Some(title) = status.title {
                    lines.push(if let Some(artist) = status.artist {
                        format!("{artist} — {title}")
                    } else {
                        title
                    });
                }
                if let Some(v) = status.volume {
                    lines.push(format!("Громкость {v}%"));
                }
                let mut reply = Reply::new(lines.join("\n"));
                let mut buttons = vec![];
                if matches!(status.state.as_str(), "playing" | "buffering") {
                    buttons.extend([("Пауза", "/pause"), ("Стоп", "/stop")]);
                } else if status.capabilities.resume {
                    buttons.push(("Продолжить", "/play"));
                }
                if status.capabilities.next {
                    buttons.push(("Дальше", "/next"));
                }
                if !buttons.is_empty() {
                    reply.row(&buttons);
                }
                if generated {
                    reply.row(&[("Сохранить прошлый фрагмент радио", "/keep")]);
                }
                reply.row(&[("Громкость", "/volume"), ("Колонки", "/devices")]);
                reply
            } else {
                Reply::new(format!("{} · офлайн", station.name))
            };
            reply.row(&[("Таймеры", "/timers"), ("Будильники", "/alarms")]);
            Ok(reply)
        }
        "/radio" | "/generate" | "/keep" => super::music::command(api, station, &cmd[1..], args)
            .await
            .map(Reply::new),
        "/volume" if args.is_empty() => {
            let mut reply = Reply::new(format!(
                "Громкость «{}». Выберите уровень или отправьте /volume 35.",
                station.name
            ));
            reply.row(&[
                ("10%", "/volume 10"),
                ("25%", "/volume 25"),
                ("50%", "/volume 50"),
                ("75%", "/volume 75"),
            ]);
            Ok(reply)
        }
        "/volume" | "/play" | "/pause" | "/stop" | "/next" | "/previous" => {
            let body = if cmd == "/volume" {
                let volume = args
                    .parse::<u8>()
                    .ok()
                    .filter(|v| *v <= 100)
                    .ok_or("Укажите громкость от 0 до 100, например /volume 35")?;
                json!({"action":"set_volume","volume":volume})
            } else {
                if !args.is_empty() {
                    return Err(format!("Команда {cmd} выполняется без параметров"));
                }
                json!({"action":if cmd=="/play" { "resume" } else { &cmd[1..] }})
            };
            let feedback = api
                .control
                .create(id, &station.name, "player", body.clone())
                .await
                .map_err(|_| "Не удалось записать команду")?;
            let result = api::apply_player_action(api, id, &body, &feedback)
                .await
                .map_err(|e| e.1)?;
            if result.delivered == 0 {
                return Err("Соединение с колонкой потеряно".into());
            }
            Ok(Reply::new(format!(
                "«{}» · команда отправлена",
                station.name
            )))
        }
        "/say" => {
            if args.is_empty() {
                return Err("Добавьте текст, например /say Доброе утро".into());
            }
            if !api.registry.is_connected(id) {
                return Err("Колонка не подключена".into());
            }
            let feedback = api
                .control
                .create(id, &station.name, "push-raw", json!({"eventText":args}))
                .await
                .map_err(|_| "Не удалось записать команду")?;
            let delivered = api::deliver_tracked(
                api,
                id,
                &feedback,
                StationCommand::Speak { text: args.into() },
            )
            .await;
            if delivered == 0 {
                return Err("Соединение с колонкой потеряно".into());
            }
            Ok(Reply::new(format!("Текст отправлен на «{}»", station.name)))
        }
        "/timer" => {
            let (minutes, title) = split(args);
            let minutes = minutes
                .parse::<u32>()
                .ok()
                .filter(|v| (1..=10080).contains(v))
                .ok_or("Укажите от 1 до 10080 минут, например /timer 10 Чай")?;
            if api.registry.alarm_support(id) == Some(false) {
                return Err("Колонка не поддерживает сигнал таймера".into());
            }
            let item = api
                .schedules
                .create_timer(
                    id,
                    CreateTimer {
                        title: title.into(),
                        duration_seconds: minutes * 60,
                    },
                )
                .await
                .map_err(|e| e.to_string())?;
            Ok(Reply::new(format!(
                "{} · {} мин · {}",
                item.title, minutes, station.name
            )))
        }
        "/alarm" | "/remind" => {
            let reminder = cmd == "/remind";
            let (clock, title) = split(args);
            let at = NaiveTime::parse_from_str(clock, "%H:%M")
                .ok()
                .filter(|t| t.format("%H:%M").to_string() == clock)
                .ok_or("Укажите время колонки, например /alarm 07:30 Подъём")?;
            if reminder && title.is_empty() {
                return Err("Добавьте текст, например /remind 19:00 Полить цветы".into());
            }
            if !reminder && api.registry.alarm_support(id) == Some(false) {
                return Err("Колонка не поддерживает штатный будильник".into());
            }
            let timezone = schedule_api::default_timezone(&api.registry, id);
            let zone = timezone
                .parse::<Tz>()
                .map_err(|_| "Неизвестен часовой пояс колонки")?;
            let now = Utc::now().with_timezone(&zone);
            let today = now.date_naive();
            // One-shot schedules use the first occurrence of a repeated wall-clock time.
            let still_ahead = zone
                .from_local_datetime(&today.and_time(at))
                .earliest()
                .map_or(now.time() < at, |candidate| candidate > now);
            let date = if still_ahead {
                today
            } else {
                today.succ_opt().ok_or("Некорректная дата будильника")?
            };
            let input = Input {
                kind: if reminder {
                    Kind::Reminder
                } else {
                    Kind::Alarm
                },
                title: if reminder {
                    title
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(120)
                        .collect()
                } else {
                    title.into()
                },
                text: if reminder {
                    title.into()
                } else {
                    String::new()
                },
                music: None,
                volume: None,
                rule: None,
                time: clock.into(),
                date: Some(date.to_string()),
                weekdays: vec![],
                timezone: timezone.clone(),
                enabled: true,
            };
            let item = api
                .schedules
                .create(id, input)
                .await
                .map_err(|e| e.to_string())?;
            Ok(Reply::new(format!(
                "{} · {} {} ({timezone}) · {}",
                item.title,
                date.format("%d.%m"),
                clock,
                station.name
            )))
        }
        "/silence" | "/snooze" => {
            // The run UUID is bound to this station and checked in the same scheduler transaction as the stop.
            uuid::Uuid::parse_str(args)
                .map_err(|_| "Откройте активный звонок в /alarms или /timers")?;
            let snooze = cmd == "/snooze";
            let item = api
                .schedules
                .end_occurrence(id, args, snooze)
                .await
                .map_err(|e| e.to_string())?;
            let action = if snooze {
                "отложен на 10 минут"
            } else {
                "запрошена остановка сигнала"
            };
            Ok(Reply::new(format!("{} · {action}", item.title)))
        }
        "/timers" | "/alarms" | "/reminders" => {
            let kind = match cmd {
                "/timers" => Kind::Timer,
                "/alarms" => Kind::Alarm,
                _ => Kind::Reminder,
            };
            let timers = kind == Kind::Timer;
            let items = if timers {
                api.schedules.list_timers(id).await
            } else {
                api.schedules.list(id).await
            }
            .map_err(|e| e.to_string())?;
            let items: Vec<_> = items.into_iter().filter(|s| s.kind == kind).collect();
            let page =
                page_number(args, items.len()).ok_or("Укажите существующую страницу списка")?;
            let mut lines = vec![if timers {
                format!("Таймеры · {}", station.name)
            } else {
                format!(
                    "{} · {}",
                    if cmd == "/alarms" {
                        "Будильники"
                    } else {
                        "Напоминания"
                    },
                    station.name
                )
            }];
            lines.extend(items.iter().skip(page * PAGE).take(PAGE).map(schedule_line));
            if items
                .iter()
                .skip(page * PAGE)
                .take(PAGE)
                .any(|item| item.active_run_id.is_some() && item.active_music.is_none())
            {
                lines.push(
                    "Одновременные штатные звонки у этой колонки останавливаются вместе.".into(),
                );
            }
            if items.is_empty() {
                lines.push(
                    if timers {
                        "Таймеров пока нет."
                    } else {
                        "Расписание пусто."
                    }
                    .into(),
                );
            }
            lines.push(
                if timers {
                    "Добавить: /timer 10 Чай"
                } else {
                    if cmd == "/alarms" {
                        "Добавить: /alarm 07:30 Подъём"
                    } else {
                        "Добавить: /remind 19:00 Полить цветы"
                    }
                }
                .into(),
            );
            let mut reply = Reply::new(lines.join("\n"));
            for item in items.iter().skip(page * PAGE).take(PAGE) {
                if let Ok(uuid) = uuid::Uuid::parse_str(&item.id) {
                    let title: String = item.title.chars().take(42).collect();
                    reply
                        .keyboard
                        .push(vec![(title, format!("/ev show {}", uuid.simple()))]);
                }
                if let Some(run) = &item.active_run_id {
                    let name = item.title.chars().take(35).collect::<String>();
                    let mut row = vec![(format!("Стоп · {name}"), format!("/silence {run}"))];
                    if item.kind == Kind::Alarm {
                        row.push((format!("Ещё 10 мин · {name}"), format!("/snooze {run}")));
                    }
                    reply.keyboard.push(row);
                }
            }
            if timers {
                reply.row(&[
                    ("5 мин", "/timer 5"),
                    ("10 мин", "/timer 10"),
                    ("30 мин", "/timer 30"),
                ]);
            }
            pages(&mut reply, cmd, page, items.len());
            Ok(reply)
        }
        _ => Err("Неизвестная команда. Отправьте /help, чтобы посмотреть список.".into()),
    }
}

pub(super) fn schedule_line(item: &Schedule) -> String {
    let active = item.active_run_id.is_some();
    let deadline = item
        .next_run_at
        .as_deref()
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok());
    let state = if active {
        if item.status == "ringing" {
            "звонит".into()
        } else {
            "сигнал отправлен".into()
        }
    } else if item.kind == Kind::Timer && matches!(item.status.as_str(), "paused" | "scheduled") {
        let (label, ms) = if item.status == "paused" {
            ("на паузе", item.remaining_ms)
        } else {
            (
                "осталось",
                deadline.map(|at| (at.to_utc() - Utc::now()).num_milliseconds()),
            )
        };
        let seconds = (ms.unwrap_or(0).max(0) + 999) / 1000;
        format!("{label} {}:{:02}", seconds / 60, seconds % 60)
    } else if let Some((at, zone)) = deadline.zip(item.timezone.parse::<Tz>().ok()) {
        format!("{} ({zone})", at.with_timezone(&zone).format("%d.%m %H:%M"))
    } else {
        match item.status.as_str() {
            "cancelled" => "отменён",
            "stopped" => "остановлен",
            "failed" => "ошибка",
            "missed" => "пропущен",
            "disabled" => "выключен",
            "scheduled" => "ожидает расписания",
            _ => "завершён",
        }
        .into()
    };
    format!("{} · {state}", item.title)
}
