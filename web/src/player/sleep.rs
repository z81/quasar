use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{api, icons::Icon, state::ControlState, timers::duration};

fn clock() -> i64 {
    js_sys::Date::now() as i64
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Timer {
    remaining_ms: i64,
    #[serde(skip, default = "clock")]
    received_at: i64,
    fade_seconds: u32,
    error: Option<String>,
}

#[derive(Deserialize)]
struct TimerResponse {
    timer: Option<Timer>,
}

#[component]
pub fn SleepTimer(mut state: ControlState) -> Element {
    let mut minutes = use_signal(|| "30".to_owned());
    let mut fade = use_signal(|| true);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut now = use_signal(clock);
    let timer = state
        .player
        .read()
        .as_ref()
        .and_then(|p| p.sleep_timer.clone());
    let active = timer.as_ref().is_some_and(|t| t.error.is_none());
    let enabled = state.can_send();
    let seconds = minutes()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=1440).contains(n))
        .map(|n| n * 60);
    let update = use_callback(move |body: Value| {
        if *busy.peek() {
            return;
        }
        let duid = state.selected.peek().clone();
        busy.set(true);
        error.set(None);
        spawn(async move {
            let url = format!("/devices/{}/sleep-timer", api::encoded(&duid));
            let result = match api::mutate(state, "POST", &url, Some(&body)).await {
                Ok(response) => response
                    .json::<TimerResponse>()
                    .await
                    .map_err(|_| "Не удалось прочитать ответ таймера сна".to_owned()),
                Err(error) => Err(error),
            };
            if duid != *state.selected.peek() {
                return;
            }
            busy.set(false);
            match result {
                Ok(response) => {
                    if let Some(player) = state.player.write().as_mut() {
                        player.sleep_timer = response.timer;
                    }
                    now.set(clock());
                }
                Err(reason) => error.set(Some(reason)),
            }
        });
    });
    use_future(move || async move {
        loop {
            TimeoutFuture::new(1000).await;
            if state
                .player
                .peek()
                .as_ref()
                .and_then(|p| p.sleep_timer.as_ref())
                .is_some_and(|t| t.error.is_none())
            {
                now.set(clock());
            }
        }
    });
    rsx! {
        details { class: "gm-dashboard",
            summary { class: "qc-button",
                Icon { name: "timer", size: 17 }
                "Таймер сна"
                if let Some(t) = &timer {
                    if t.error.is_some() { Icon { name: "alert", size: 16 } }
                    else {
                        span { role: "timer", aria_label: "До остановки музыки", "{duration(t.remaining_ms - (now() - t.received_at).max(0))}" }
                    }
                }
                Icon { name: "chevron", size: 16 }
            }
            form { class: "gm-form gm-compose", onsubmit: move |event| {
                event.prevent_default();
                if let Some(seconds) = seconds {
                    update.call(json!({"action":"set","duration_seconds":seconds,"fade_seconds":if fade() {30} else {0}}));
                }
            },
                if let Some(t) = &timer {
                    if let Some(reason) = &t.error { p { class: "form-feedback failure", role: "status", "{reason}" } }
                    else if t.fade_seconds > 0 { p { "Громкость плавно снизится за последние {t.fade_seconds} сек." } }
                }
                label { r#for: "sleep-duration", "Остановить музыку через" }
                div { class: "gm-duration",
                    div { class: "gm-unit",
                        input { class: "qc-input", id: "sleep-duration", inputmode: "numeric", aria_invalid: seconds.is_none(),
                            aria_describedby: "sleep-unit", value: minutes, oninput: move |e| minutes.set(e.value()) }
                        span { id: "sleep-unit", "мин" }
                    }
                }
                label {
                    input { r#type: "checkbox", checked: fade(), onchange: move |e| fade.set(e.checked()) }
                    " Плавно снизить громкость за 30 секунд"
                }
                div { class: "gm-actions",
                    button { class: "qc-button qc-primary", r#type: "submit", disabled: busy() || !enabled || seconds.is_none(),
                        if active { "Изменить время" } else { "Запустить таймер" }
                    }
                    if timer.is_some() {
                        button { class: "qc-button", r#type: "button", disabled: busy(), onclick: move |_| update.call(json!({"action":"cancel"})),
                            if active { "Отменить таймер" } else { "Закрыть" }
                        }
                    }
                }
                if let Some(message) = error() { p { class: "form-feedback failure", role: "alert", "{message}" } }
            }
        }
    }
}
