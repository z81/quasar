use super::{
    array, button, field, item_id, item_key, label, page, pages, split, time, ApiState, Reply, PAGE,
};
use serde_json::{json, Value};

async fn request(api: &ApiState, duid: &str, body: Value) -> Result<Value, String> {
    crate::spoken::command(api, duid, body)
        .await
        .map_err(|(_, e)| e)
}

fn book_button(caption: impl Into<String>, op: &str, key: &str) -> (String, String) {
    button(caption, format!("books {op} {key}"))
}

fn detail(data: &Value, id: &str, key: &str) -> Result<Reply, String> {
    let item = array(data, "items")
        .iter()
        .find(|v| v["id"] == id)
        .ok_or("Запись удалена из библиотеки.")?;
    let active = (&data["active"])
        .as_object()
        .filter(|a| a.get("id").is_some_and(|v| v == id));
    let duration = item["duration"].as_f64().unwrap_or(0.0) as u64;
    let position = active
        .and_then(|a| a.get("position"))
        .or(item.get("position"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let mut r = Reply::new(format!(
        "{} · {}\n{}",
        if item["kind"] == "book" {
            "Аудиокнига"
        } else {
            "Подкаст"
        },
        field(item, "title"),
        field(item, "series")
    ));
    if duration > 0 {
        r.text.push_str(&format!(
            "\nЗакладка {} / {}",
            time(position as u64),
            time(duration)
        ));
        let playing = active
            .and_then(|a| a["state"].as_str())
            .is_some_and(|s| matches!(s, "playing" | "buffering"));
        r.keyboard.push(vec![if playing {
            book_button("⏸ Пауза и закладка", "pause", key)
        } else {
            book_button("▶ С закладки", "play", key)
        }]);
        if let Some(active) = active {
            let mut nav = vec![
                book_button("−30 с", "back", key),
                book_button("+30 с", "fwd", key),
            ];
            if array(item, "chapters").len() > 1 {
                nav.push(book_button("Главы", "ch", key));
            }
            r.keyboard.push(nav);
            let (name, op) = if !active["sleep_at"].is_null() {
                ("Отменить сон", "wake")
            } else {
                ("Остановить в конце главы / выпуска", "sleep")
            };
            r.keyboard.push(vec![book_button(name, op, key)]);
            if let Some(e) = active["error"].as_str() {
                r.text.push_str(&format!("\n{e}"));
            }
        }
    } else if item["downloading"] == true {
        r.text.push_str("\nВыпуск загружается");
    } else {
        r.keyboard
            .push(vec![book_button("Скачать выпуск", "load", key)]);
    }
    if let Some(e) = item["error"].as_str() {
        r.text.push_str(&format!("\n{e}"));
    }
    r.keyboard.push(vec![
        book_button("Удалить…", "remove", key),
        book_button("Обновить", "item", key),
    ]);
    r.row(&[("‹ Библиотека", "/music books")]);
    Ok(r)
}

pub(super) async fn handle(api: &ApiState, duid: &str, args: &str) -> Result<Reply, String> {
    let (cmd, rest) = split(args);
    let (key, extra) = split(rest);
    match cmd {
        "" | "page" => {
            let data = request(api, duid, json!({"action":"spoken_library"})).await?;
            let items = array(&data, "items");
            let index = page(rest, items.len())?;
            let mut r = Reply::new(if items.is_empty() {
                "Книги и подкасты · библиотека пуста"
            } else {
                "Книги и подкасты"
            });
            if let Some(active) = item_key(field(&data["active"], "id")) {
                r.keyboard
                    .push(vec![book_button("Сейчас открыто", "item", &active)]);
            }
            for item in items.iter().skip(index * PAGE).take(PAGE) {
                if let Some(key) = item_key(field(item, "id")) {
                    let series = field(item, "series");
                    let title = field(item, "title");
                    let caption = if series.is_empty() {
                        label(title)
                    } else {
                        label(&format!("{series} · {title}"))
                    };
                    r.keyboard.push(vec![book_button(caption, "item", &key)]);
                }
            }
            pages(&mut r, "books page", index, items.len());
            r.row(&[
                ("Добавить книгу или RSS", "/music books add"),
                ("‹ Музыка", "/music"),
            ]);
            Ok(r)
        }
        "add" => {
            let mut r=Reply::new("Пришлите аудиофайл до 20 МиБ с подписью /book Название. Файлы до 512 МиБ можно загрузить в веб-пульте.\nRSS подкаста: /music books rss https://…");
            r.row(&[("‹ Библиотека", "/music books")]);
            Ok(r)
        }
        "rss" => {
            let url =
                reqwest::Url::parse(rest).map_err(|_| "Укажите публичный HTTPS-адрес RSS.")?;
            if url.scheme() != "https"
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err("Укажите публичный HTTPS-адрес RSS.".into());
            }
            request(api, duid, json!({"action":"import_feed","url":rest})).await?;
            let mut r = Reply::new("RSS обработан.");
            r.row(&[("К выпускам", "/music books")]);
            Ok(r)
        }
        "item" | "ch" | "go" | "pause" | "play" | "back" | "fwd" | "sleep" | "wake" | "load"
        | "remove" | "delete" => {
            let id = item_id(key)?;
            if cmd == "remove" {
                let mut r = Reply::new("Удалить запись и её закладку из библиотеки?");
                r.keyboard.push(vec![
                    book_button("Удалить", "delete", key),
                    book_button("Отмена", "item", key),
                ]);
                return Ok(r);
            }
            let body = match cmd {
                "item" | "ch" => json!({"action":"spoken_library"}),
                "go" => {
                    json!({"action":"seek_spoken_audio","item":id,"chapter":extra.parse::<usize>().map_err(|_|"Укажите номер главы.")?})
                }
                "pause" | "play" => {
                    json!({"action":if cmd=="pause"{"pause_spoken_audio"}else{"resume_spoken_audio"},"item":id})
                }
                "back" | "fwd" => {
                    json!({"action":"seek_spoken_audio","item":id,"seconds":if cmd=="back"{-30}else{30}})
                }
                "sleep" | "wake" => {
                    json!({"action":"sleep_after_chapter","enabled":cmd=="sleep","item":id})
                }
                "load" => json!({"action":"download_episode","item":id}),
                "delete" => json!({"action":"remove_item","item":id}),
                _ => unreachable!(),
            };
            if cmd == "play" && !api.registry.is_connected(duid) {
                return Err("Колонка не подключена.".into());
            }
            let data = request(api, duid, body).await?;
            if cmd == "delete" {
                let mut r = Reply::new("Запись удалена.");
                r.row(&[("‹ Библиотека", "/music books")]);
                return Ok(r);
            }
            if cmd == "ch" {
                let item = array(&data, "items")
                    .iter()
                    .find(|v| v["id"] == id)
                    .ok_or("Запись больше не в библиотеке.")?;
                let chapters = array(item, "chapters");
                let index = page(extra, chapters.len())?;
                let mut r = Reply::new(format!("Главы · {}", field(item, "title")));
                for (i, ch) in chapters.iter().enumerate().skip(index * PAGE).take(PAGE) {
                    r.keyboard.push(vec![button(
                        format!(
                            "{} · {}",
                            time(ch["start"].as_f64().unwrap_or(0.) as u64),
                            label(field(ch, "title"))
                        ),
                        format!("books go {key} {}", i + 1),
                    )]);
                }
                pages(&mut r, &format!("books ch {key}"), index, chapters.len());
                r.keyboard
                    .push(vec![book_button("‹ К записи", "item", key)]);
                return Ok(r);
            }
            detail(&data, &id, key)
        }
        _ => Err("Откройте библиотеку командой /music books.".into()),
    }
}
