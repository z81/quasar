//! Launch existing, permitted scenarios on the scheduler shared with the panel.
use std::sync::Arc;

use super::{
    commands::{page_number, pages, Reply, PAGE},
    home::key,
};
use crate::{automations::AutomationState, stations::StationSummary};

fn run_state(status: &str) -> &str {
    match status {
        "running" => "выполняется",
        "completed" => "завершён",
        "failed" => "ошибка",
        "cancelled" => "остановлен",
        "missed" => "пропущен",
        other => other,
    }
}

pub(super) async fn handle(
    state: &Arc<AutomationState>,
    station: &StationSummary,
    args: &str,
    grants: &super::access::Grants,
) -> Result<Reply, String> {
    let duid = &station.duid;
    let document = state
        .document(duid)
        .await
        .map_err(|_| "Не удалось прочитать сценарии.")?;
    let version = document.revision.to_string();
    let scene_key = |id: &str| key(&["scene", duid, &version, id]);
    let run_key = |id: &str| key(&["run", duid, id]);
    let visible_run = |(_, scenario, revision): &(String, String, u64)| {
        grants.all_scene_steps()
            || (*revision == document.revision && grants.scene(&document, scenario))
    };
    let words: Vec<_> = args.split_whitespace().collect();
    let stale = "Список изменился. Откройте /scenes заново.";
    let mut reply = match words.as_slice() {
        [] | ["p", _] => {
            let scenes: Vec<_> = document
                .scenarios
                .iter()
                .filter(|s| grants.scene(&document, &s.id))
                .collect();
            let n = page_number(words.get(1).copied().unwrap_or(""), scenes.len()).ok_or(stale)?;
            let mut reply = Reply::new(if scenes.is_empty() {
                "Нет доступных для запуска сценариев."
            } else {
                "Сценарии · выберите для запуска"
            });
            for scene in scenes.iter().skip(n * PAGE).take(PAGE) {
                reply.row(&[(
                    &scene.name,
                    &format!("/scenes open {}", scene_key(&scene.id)),
                )]);
            }
            pages(&mut reply, "/scenes p", n, scenes.len());
            reply
        }
        [op @ ("open" | "run"), k] => {
            let scene = document
                .scenarios
                .iter()
                .find(|s| scene_key(&s.id) == *k && grants.scene(&document, &s.id))
                .ok_or(stale)?;
            if *op == "open" {
                let mut reply = Reply::new(format!(
                    "{} · шагов: {}\nЗапустить на колонке «{}»?",
                    scene.name,
                    scene.nodes.len(),
                    station.name
                ));
                reply.row(&[("Запустить", &format!("/scenes run {k}"))]);
                reply
            } else {
                let id = scene.id.clone();
                let run = state
                    .launch_from_telegram(duid, document.clone(), &id)
                    .await?;
                let mut reply = Reply::new("Сценарий запущен.");
                reply.row(&[(
                    "Остановить выполнение",
                    &format!("/scenes stop {}", run_key(&run)),
                )]);
                reply
            }
        }
        ["history"] | ["history", _] => {
            let history = state
                .history(duid)
                .await
                .map_err(|_| "Не удалось прочитать историю.")?;
            let history: Vec<_> = history
                .into_iter()
                .filter(|run| grants.all_scene_steps() || grants.scene(&document, &run.scenario_id))
                .collect();
            let n = page_number(words.get(1).copied().unwrap_or(""), history.len()).ok_or(stale)?;
            let mut reply = Reply::new(if history.is_empty() {
                "История запусков пуста."
            } else {
                "История запусков"
            });
            for run in history.iter().skip(n * PAGE).take(PAGE) {
                let date = chrono::DateTime::parse_from_rfc3339(&run.started_at)
                    .map(|time| {
                        let tz = station
                            .timezone
                            .as_deref()
                            .and_then(|s| s.parse::<chrono_tz::Tz>().ok())
                            .unwrap_or(chrono_tz::UTC);
                        time.with_timezone(&tz).format("%d.%m %H:%M %Z").to_string()
                    })
                    .unwrap_or_default();
                reply.text.push_str(&format!(
                    "\n{date} · {} · {}",
                    run.name,
                    run_state(&run.status)
                ));
            }
            pages(&mut reply, "/scenes history", n, history.len());
            reply
        }
        ["stop", k] => {
            let run = state
                .current_run(duid)
                .await
                .filter(visible_run)
                .map(|(id, _, _)| id)
                .filter(|id| run_key(id) == *k)
                .ok_or("Этот запуск уже завершён.")?;
            if !state.stop_run(duid, Some(&run)).await {
                return Err("Этот запуск уже завершён.".into());
            }
            Reply::new("Запрошена остановка сценария.")
        }
        _ => return Err(stale.into()),
    };
    if !matches!(words.as_slice(), ["run" | "stop", _]) {
        if let Some((run, _, _)) = state.current_run(duid).await.filter(visible_run) {
            reply.row(&[(
                "Остановить текущий запуск",
                &format!("/scenes stop {}", run_key(&run)),
            )]);
        }
    }
    if words.first() != Some(&"history") {
        reply.row(&[("История запусков", "/scenes history")]);
    }
    if !words.is_empty() {
        reply.row(&[("К сценариям", "/scenes")]);
    }
    Ok(reply)
}
