use serde_json::json;

use crate::{api::ApiState, generated_music, stations::StationSummary};

pub(super) async fn command(
    api: &ApiState,
    station: &StationSummary,
    cmd: &str,
    args: &str,
) -> Result<String, String> {
    let prompt = args.trim();
    let (function, arguments, confirmation) = match cmd {
        "radio" if prompt.is_empty() => return Err("Пример: /radio ночной джаз без вокала".into()),
        "generate" if prompt.is_empty() => {
            return Err("Пример: /generate спокойное фортепиано".into())
        }
        "radio" => (
            "start_music_radio",
            json!({"prompt": prompt}),
            "Готовлю AI-радио",
        ),
        "generate" => ("generate_music", json!({"prompt": prompt}), "Готовлю трек"),
        "keep" if !prompt.is_empty() => {
            return Err("Чтобы сохранить недавний фрагмент, отправьте /keep.".into())
        }
        "keep" => (
            "save_recent_radio_track",
            json!({}),
            "Фрагмент радио сохранён",
        ),
        _ => return Err("Неизвестная музыкальная команда".into()),
    };
    generated_music::invoke(api, &station.duid, function, arguments)
        .await
        .map_err(|(_, message)| message)?;
    Ok(format!("{confirmation} · {}", station.name))
}
