use super::commands::{page_number, pages, Reply, PAGE};
use crate::{api::ApiState, stations::StationSummary};

pub(super) async fn handle(
    api: &ApiState,
    station: &StationSummary,
    cmd: &str,
    args: &str,
) -> Result<Reply, String> {
    let id = &station.duid;
    if cmd == "/ask" {
        if args.is_empty() {
            return Ok(Reply::new(
                "Введите вопрос, например /ask Почему небо голубое?",
            ));
        }
        let runtime = api.runtime.snapshot();
        if !runtime.processor_ready() {
            return Err("Языковая модель не подключена.".into());
        }
        use crate::openrouter::ChatMessage;
        use futures_util::StreamExt;
        let messages = [ChatMessage::system("Ты Алиса в Telegram. Отвечай на вопрос по-русски, кратко. У тебя нет инструментов для управления устройствами. Для управления доступно /menu."), ChatMessage::user(args)];
        let response = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let session = uuid::Uuid::new_v4().to_string();
            let mut stream = runtime
                .llm
                .chat_stream(&runtime.config.processor_model, &messages, &session)
                .await?;
            let mut text = String::new();
            while let Some(chunk) = stream.next().await {
                text.push_str(&chunk?.0);
                if text.len() >= 16384 {
                    break;
                }
            }
            anyhow::ensure!(!text.trim().is_empty());
            Ok::<_, anyhow::Error>(text)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or("Алиса не смогла ответить. Попробуйте позже.")?;
        return Ok(Reply::new(response));
    }
    if cmd == "/weather" {
        let weather = if args.is_empty() {
            api.weather.for_device(id).await
        } else {
            api.weather.for_city(args).await
        }
        .map_err(|_| "Не удалось получить погоду. Попробуйте позже.")?;
        let Some(location) = weather.location else {
            return Ok(Reply::new("Укажите город, например /weather Москва."));
        };
        let mut lines = vec![format!("Погода · {}", location.name)];
        if let Some(now) = weather.current {
            let t = now
                .temperature
                .map(|v| format!("{v:.0} °C · "))
                .unwrap_or_default();
            lines.push(format!("Сейчас {t}{}", now.description));
        }
        for day in weather.daily.iter().take(5) {
            let range = day
                .temperature_min
                .zip(day.temperature_max)
                .map(|(a, b)| format!("{a:.0}…{b:.0} °C · "))
                .unwrap_or_default();
            lines.push(format!("{} · {range}{}", day.date, day.description));
        }
        if weather.stale {
            lines.push("Показан сохранённый прогноз.".into());
        }
        if lines.len() == 1 {
            lines.push("Прогноз временно недоступен.".into());
        }
        return Ok(Reply::new(lines.join("\n")));
    }
    if let Ok(uuid) = uuid::Uuid::parse_str(args) {
        let record = api
            .control
            .station_record(id, &uuid.to_string())
            .await
            .ok_or("Запись этой колонки не найдена.")?;
        let mut lines = vec![record.label, record.created_at, record.status];
        if record.path.ends_with("/push-text") || record.path.ends_with("/push-raw") {
            lines.push(record.text);
            if let Some(response) = record.response {
                lines.push(response);
            }
        }
        lines.extend(
            record
                .actions
                .into_iter()
                .map(|a| format!("{} · {}", a.name, a.status)),
        );
        lines.extend(
            record
                .timings
                .into_iter()
                .map(|t| format!("{} · {} мс", t.label, t.elapsed_ms)),
        );
        let mut reply = Reply::new(lines.join("\n"));
        reply.row(&[("‹ История", "/history")]);
        return Ok(reply);
    }
    let records = api.control.history(Some(id)).await;
    let page =
        page_number(args, records.len()).ok_or("Откройте /history, чтобы выбрать реплику.")?;
    let mut reply = Reply::new(format!("История «{}» · {}", station.name, records.len()));
    for record in records.iter().skip(page * PAGE).take(PAGE) {
        let time = record
            .created_at
            .chars()
            .take(16)
            .collect::<String>()
            .replace('T', " ");
        let title = if record.text.is_empty()
            || !(record.path.ends_with("/push-text") || record.path.ends_with("/push-raw"))
        {
            record.label.clone()
        } else {
            record
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(36)
                .collect()
        };
        if let Ok(id) = uuid::Uuid::parse_str(&record.id) {
            reply.keyboard.push(vec![(
                format!("{time} · {title}"),
                format!("/history {}", id.simple()),
            )]);
        }
    }
    pages(&mut reply, "/history", page, records.len());
    Ok(reply)
}
