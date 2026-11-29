//! Temporary station effects available to the paired owner chat.
use super::commands::{page_number, pages, split, Reply, PAGE};
use crate::{
    animation_presets::{self, Preset},
    api::{display as native, ApiState},
    device_access::{display, operations, ring},
    device_tools, display_widgets,
    stations::StationSummary,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const DURATION_MS: u64 = 5000;

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    args: &str,
) -> Result<Reply, String> {
    let id = &station.duid;
    let (action, args) = split(args);
    if action.is_empty() {
        let mut reply = Reply::new(format!("Анимации · {}", station.name));
        reply.row(&[("Реакции прошивки", "/anim native")]);
        if station.platform == "cucumber" {
            reply.row(&[("Дисплей", "/anim display"), ("Надпись", "/anim text")]);
            reply.row(&[("Кольцо", "/anim ring"), ("Логотип", "/anim logo")]);
            reply.row(&[("Пресеты", "/anim presets"), ("Состояние", "/anim state")]);
            if let Some(name) = api.registry.widgets.sensor_label(id) {
                reply.row(&[(&format!("Показать датчик · {name}"), "/anim widget")]);
            }
        }
        return Ok(reply);
    }
    if action == "native" {
        return firmware(api, id, args);
    }
    if station.platform != "cucumber" {
        return Err("Дисплей, кольцо и логотип доступны на Станции Миди".into());
    }
    match (action, args) {
        ("presets", _) => return presets(api, id, args).await,
        ("state", "") => {
            let target = device_tools::station_target(api, station).await?;
            let frame = device_tools::live_frame(&target).await?;
            return Ok(back(live_state(&frame)));
        }
        ("widget", "") => {
            let value = display_widgets::show_selected(api, id).await?;
            return Ok(back(format!("На дисплее показано значение {value}")));
        }
        ("display" | "ring" | "logo", "") => return Ok(effects_menu(action)),
        ("text", "") => {
            let mut reply = back("Напишите /anim text HELLO. В надписи помещается до 32 символов. Для своей яркости и длительности добавьте, например, | 60 5000.");
            reply.row(&[("Показать HELLO", "/anim text HELLO")]);
            return Ok(reply);
        }
        ("frame", "") => {
            return Ok(back("Перечислите сегменты через запятую. Например, /anim frame A1,B1,C1. После списка можно указать яркость в процентах и время в миллисекундах."));
        }
        _ => {}
    }
    let light = matches!(action, "ring" | "logo");
    let script = match action {
        "preset" => {
            let list = animation_presets::saved(&api.storage, id).await?;
            let preset = list
                .iter()
                .find(|item| preset_key(item) == args || item.name == args)
                .ok_or("Пресет больше не доступен. Откройте /anim presets")?;
            display::sequence_script(&preset.frames, preset.repeat)?
        }
        "display" | "frame" => {
            let (effect, options) = split(args);
            let (brightness, duration) = levels(options, 60)?;
            if action == "frame" {
                let segments = effect.split(',').map(str::to_owned).collect::<Vec<_>>();
                display::frame_script(&segments, brightness, duration)?
            } else {
                display::animation_script(effect, brightness, duration)?
            }
        }
        "text" => {
            let (text, options) = args.split_once('|').unwrap_or((args, ""));
            let (brightness, duration) = levels(options, 60)?;
            display::script(text.trim(), brightness, duration)?
        }
        "ring" | "logo" => {
            let (effect, options) = split(args);
            let (color, options) = if options.starts_with('#') {
                split(options)
            } else {
                ("#a855f7", options)
            };
            let (brightness, duration) = levels(options, 40)?;
            let target = if action == "ring" {
                ring::Target::Ring
            } else {
                ring::Target::Logo
            };
            ring::script(target, effect, color, brightness, duration)?
        }
        _ => return Err("Откройте /anim и выберите действие".into()),
    };
    let target = device_tools::station_target(api, station).await?;
    let _guard = operations::exclusive(&target).await?;
    let (code, output) = operations::execute(&target, &script).await?;
    let outcome = if light {
        ring::result(code, &output)
    } else {
        display::result(code, &output)
    }?;
    Ok(back(if outcome == "completed" {
        "Показ завершён"
    } else {
        "Показ прерван штатной индикацией колонки"
    }))
}

fn back(text: impl Into<String>) -> Reply {
    let mut reply = Reply::new(text);
    reply.row(&[("‹ Анимации", "/anim")]);
    reply
}

fn firmware(api: &ApiState, id: &str, args: &str) -> Result<Reply, String> {
    if !args.is_empty() {
        let (effect, duration) = split(args);
        let duration = if duration.is_empty() {
            DURATION_MS
        } else {
            duration
                .parse()
                .map_err(|_| "Укажите длительность в миллисекундах")?
        };
        native::queue(api, id, effect, duration).map_err(|(_, message)| message)?;
        return Ok(back("Реакция отправлена на колонку"));
    }
    let available = api.registry.display_capability(id);
    let animations = available
        .as_ref()
        .map(|(_, cap)| cap.animations())
        .unwrap_or_default();
    let header = if !api.registry.is_connected(id) {
        "Колонка не подключена"
    } else if available.is_none() {
        "Колонка ещё не сообщила о возможностях дисплея"
    } else if animations.is_empty() {
        "Прошивка не объявила доступных реакций"
    } else {
        "Какую реакцию показать?"
    };
    let mut reply = Reply::new(header);
    for pair in animations.chunks(2) {
        reply.keyboard.push(
            pair.iter()
                .map(|a| (a.label.to_owned(), format!("/anim native {}", a.id)))
                .collect(),
        );
    }
    reply.row(&[("‹ Анимации", "/anim")]);
    Ok(reply)
}

fn effects_menu(kind: &str) -> Reply {
    let screen = kind == "display";
    let mut reply = Reply::new(if screen {
        "Выберите эффект дисплея. Для своей яркости и длительности напишите, например, /anim display wave 60 5000."
    } else if kind == "ring" {
        "Выберите эффект кольца. Для своего цвета, яркости и длительности напишите, например, /anim ring wave #A855F7 40 5000."
    } else {
        "Выберите эффект логотипа. Для своего цвета, яркости и длительности напишите, например, /anim logo pulse #A855F7 40 5000."
    });
    let third = if screen {
        ("Орбита", "orbit")
    } else {
        ("Радуга", "rainbow")
    };
    let effects = [("Волна", "wave"), ("Пульс", "pulse"), third];
    reply.keyboard.push(
        effects
            .iter()
            .map(|(label, effect)| (label.to_string(), format!("/anim {kind} {effect}")))
            .collect(),
    );
    if screen {
        reply.row(&[("Свой рисунок", "/anim frame"), ("Надпись", "/anim text")]);
    }
    reply.row(&[("‹ Анимации", "/anim")]);
    reply
}

fn levels(options: &str, default_level: u8) -> Result<(u8, u64), String> {
    let mut args = options.split_whitespace();
    let level = args
        .next()
        .map(str::parse)
        .transpose()
        .map_err(|_| "Укажите яркость от 0 до 100")?
        .unwrap_or(default_level);
    let duration = args
        .next()
        .map(str::parse)
        .transpose()
        .map_err(|_| "Укажите длительность в миллисекундах")?
        .unwrap_or(DURATION_MS);
    if args.next().is_some() {
        return Err("После эффекта укажите только яркость и длительность".into());
    }
    Ok((level, duration))
}

fn preset_key(preset: &Preset) -> String {
    hex::encode(&Sha256::digest(preset.name.as_bytes())[..12])
}

async fn presets(api: &ApiState, id: &str, args: &str) -> Result<Reply, String> {
    let list = animation_presets::saved(&api.storage, id).await?;
    let page = page_number(args, list.len()).ok_or("Страница пресетов недоступна")?;
    let mut reply = Reply::new(if list.is_empty() {
        "На колонке нет сохранённых пресетов"
    } else {
        "Какой пресет показать?"
    });
    for preset in list.iter().skip(page * PAGE).take(PAGE) {
        reply.row(&[(
            &preset.name,
            &format!("/anim preset {}", preset_key(preset)),
        )]);
    }
    pages(&mut reply, "/anim presets", page, list.len());
    reply.row(&[("‹ Анимации", "/anim")]);
    Ok(reply)
}

fn live_state(frame: &Value) -> String {
    let display = if frame["display_available"] == true {
        let lit: Vec<_> = frame["segments"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, value)| value.as_f64().unwrap_or_default() > 0.0)
            .map(|(name, _)| name.as_str())
            .collect();
        if lit.is_empty() {
            "погашен".into()
        } else {
            lit.join(", ")
        }
    } else {
        "нет данных".into()
    };
    let mut lines = vec![format!("Дисплей · {display}")];
    for (label, key) in [("Кольцо", "ring"), ("Логотип", "logo")] {
        let state = match frame[key].as_array() {
            Some(pixels) => {
                let lit = pixels
                    .iter()
                    .filter(|pixel| {
                        pixel.as_array().is_some_and(|rgb| {
                            rgb.iter()
                                .any(|channel| channel.as_u64().unwrap_or_default() > 0)
                        })
                    })
                    .count();
                if lit == 0 {
                    "погашен".into()
                } else {
                    format!("горят {lit} из {}", pixels.len())
                }
            }
            None => "нет данных".into(),
        };
        lines.push(format!("{label} · {state}"));
    }
    lines.join("\n")
}
