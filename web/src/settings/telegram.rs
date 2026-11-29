mod home_rules;

use dioxus::prelude::*;
use gloo_timers::future::TimeoutFuture;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{api, icons::Icon, state::ControlState};

const ENDPOINT: &str = "/settings/telegram";

#[derive(Clone, Deserialize, PartialEq)]
struct Bot {
    configured: bool,
    enabled: bool,
    linked: bool,
    username: Option<String>,
    #[serde(default)]
    notifications: Notifications,
    #[serde(default)]
    home_rules: Vec<home_rules::Rule>,
    status: Option<String>,
}

#[derive(Clone, Default, Deserialize, PartialEq)]
struct Notifications {
    alarms: bool,
    timers: bool,
    music: bool,
}

#[derive(Deserialize)]
struct Response {
    #[serde(flatten)]
    bot: Bot,
    pair_code: Option<String>,
    expires_in: Option<u32>,
}

#[derive(Clone, PartialEq)]
struct Invitation {
    code: String,
    until_ms: f64,
}

#[component]
pub fn TelegramSettings(state: ControlState) -> Element {
    rsx! {
        section { class: "card settings-card telegram-settings", aria_label: "Telegram-бот",
            h2 { "Telegram-бот" }
            BotSettings { state }
        }
    }
}

#[component]
fn BotSettings(state: ControlState) -> Element {
    let mut view = use_resource(move || api::get::<Bot>(state, ENDPOINT));
    let mut invitation = use_signal(|| None::<Invitation>);
    let mut token = use_signal(String::new);
    let mut current_token = use_signal(String::new);
    let mut verified = use_signal(|| false);
    let mut replacing = use_signal(|| false);
    let mut unlinking = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut feedback = use_signal(|| None::<String>);

    let submit = use_callback(move |mut body: Value| {
        if *busy.peek() {
            return;
        }
        let owner = state.auth.peek().authenticated;
        if !owner && !current_token.peek().trim().is_empty() {
            body["current_token"] = json!(current_token.peek().trim());
        }
        busy.set(true);
        feedback.set(None);
        spawn(async move {
            let result = match api::mutate(state, "POST", ENDPOINT, Some(&body)).await {
                Ok(response) => response
                    .json::<Response>()
                    .await
                    .map_err(|_| "Не удалось прочитать ответ сервера".to_string()),
                Err(error) => Err(error),
            };
            match result {
                Ok(reply) => {
                    let pending = reply
                        .pair_code
                        .zip(reply.expires_in)
                        .map(|(code, seconds)| Invitation {
                            code,
                            until_ms: js_sys::Date::now() + f64::from(seconds) * 1000.0,
                        });
                    invitation.set(pending);
                    if !owner {
                        if let Some(new_token) = body.get("token").and_then(Value::as_str) {
                            current_token.set(new_token.to_owned());
                        }
                        verified.set(true);
                    }
                    token.set(String::new());
                    replacing.set(false);
                    unlinking.set(false);
                    view.set(Some(Ok(reply.bot)));
                }
                Err(error) => {
                    if !owner && error.starts_with("HTTP 403:") {
                        current_token.set(String::new());
                        verified.set(false);
                    }
                    feedback.set(Some(error));
                }
            }
            busy.set(false);
        });
    });

    let info = match view() {
        Some(Ok(bot)) => bot,
        Some(Err(error)) => {
            return rsx! {
                p { class: "form-feedback failure", role: "alert", "{error}" }
                button { class: "qc-button", r#type: "button", onclick: move |_| view.restart(), "Повторить" }
            }
        }
        None => {
            return rsx! { p { class: "form-help", role: "status", "Загружаем настройки Telegram…" } }
        }
    };
    let needs_proof = info.configured && !(state.auth)().authenticated && !verified();
    let controls_disabled = busy() || (needs_proof && current_token.read().trim().is_empty());
    let username = info.username.unwrap_or_default();
    let bot_url = format!("https://t.me/{}", api::encoded(&username));
    rsx! {
        if needs_proof {
            label { class: "form-field",
                span { id: "telegram-proof-label", "Текущий токен бота" }
                input { r#type: "password", autocomplete: "off", autocapitalize: "none", spellcheck: "false",
                    disabled: busy(), aria_labelledby: "telegram-proof-label", aria_describedby: "telegram-proof-help",
                    value: current_token, oninput: move |e| current_token.set(e.value()) }
                small { id: "telegram-proof-help", "Введите токен из BotFather и выберите действие. Он понадобится снова при следующем открытии настроек." }
            }
        }
        if info.configured {
            div { class: "telegram-connection",
                div {
                    a { class: "telegram-account", href: bot_url.clone(), target: "_blank", rel: "noopener noreferrer", "@{username}" }
                    p { class: "form-help", if info.enabled { "Бот включён" } else { "Бот выключен" } }
                }
                button { class: "qc-button", r#type: "button", disabled: controls_disabled,
                    onclick: move |_| submit.call(json!({"action":if info.enabled { "disable" } else { "enable" }})),
                    Icon { name: "power", size: 16 }
                    if info.enabled { "Выключить бота" } else { "Включить бота" }
                }
            }
            if let Some(reason) = info.status {
                p { class: "form-feedback failure", role: "status", "{reason}" }
            }
            h3 { "Владелец и участники" }
            if info.linked {
                p { class: "form-help", role: "status", "Чат владельца привязан. Поделитесь с участниками ссылкой на бота выше. Когда человек напишет боту, вы получите заявку. Управление доступом — /users." }
                if unlinking() {
                    p { class: "form-help", "Отвязать владельца? Все участники потеряют доступ, а заявки будут удалены." }
                    div { class: "gm-actions",
                        button { class: "qc-button", r#type: "button", disabled: controls_disabled, onclick: move |_| submit.call(json!({"action":"unlink"})), "Да, отвязать" }
                        button { class: "qc-button", r#type: "button", disabled: busy(), onclick: move |_| unlinking.set(false), "Отмена" }
                    }
                } else {
                    button { class: "text-button", r#type: "button", disabled: controls_disabled, onclick: move |_| unlinking.set(true), "Отвязать владельца" }
                }
            } else if let Some(invite) = invitation() {
                Pairing { key: "{invite.code}", state, invite, bot_url: bot_url.clone(),
                    onpoll: move |updated: Bot| {
                        if updated.linked || !updated.enabled { invitation.set(None); }
                        view.set(Some(Ok(updated)));
                    },
                    onexpire: move |_| {
                        invitation.set(None);
                        feedback.set(Some("Ссылка истекла. Создайте новую, чтобы привязать чат.".into()));
                    }
                }
            } else if info.enabled {
                p { class: "form-help", "Откройте одноразовую ссылку в своём Telegram, чтобы стать владельцем и одобрять заявки." }
                button { class: "qc-button qc-primary", r#type: "button", disabled: controls_disabled, onclick: move |_| submit.call(json!({"action":"pair"})),
                    Icon { name: "user", size: 16 } "Привязать владельца"
                }
            } else {
                p { class: "form-help", "Включите бота, чтобы привязать личный чат." }
            }
        }
        if info.linked {
            h3 { "Уведомления владельцу" }
            for (event, label, enabled) in [
                ("alarms", "Будильник сработал", info.notifications.alarms),
                ("timers", "Таймер закончился", info.notifications.timers),
                ("music", "Трек сгенерирован", info.notifications.music),
            ] {
                label { class: "toggle-field", key: "{event}",
                    span { "{label}" }
                    input { r#type: "checkbox", checked: enabled, disabled: controls_disabled,
                        onclick: move |e| {
                            e.prevent_default();
                            submit.call(json!({"action":"notification","event":event,"enabled":!enabled}));
                        }
                    }
                }
            }
        }
        if info.linked {
            home_rules::HomeRules { state, rules: info.home_rules, disabled: controls_disabled,
                submit: move |payload| submit.call(payload) }
        }
        if !info.configured || replacing() {
            form { class: "telegram-token-form", onsubmit: move |e| {
                e.prevent_default();
                let value = token.read().trim().to_owned();
                if !controls_disabled && !value.is_empty() { submit.call(json!({"action":"configure","token":value})); }
            },
                if !info.configured {
                    p { class: "settings-intro", "Управляйте музыкой, таймерами и будильниками в личном чате." }
                }
                label { class: "form-field",
                    span { id: "telegram-token-label", if replacing() { "Новый токен бота" } else { "Токен бота" } }
                    input { r#type: "password", required: true, autocomplete: "new-password", autocapitalize: "none", spellcheck: "false",
                        aria_labelledby: "telegram-token-label", aria_describedby: "telegram-token-help", disabled: busy(), value: token, oninput: move |e| token.set(e.value()) }
                    small { id: "telegram-token-help", "Получите токен командой /newbot в "
                        a { href: "https://t.me/BotFather", target: "_blank", rel: "noopener noreferrer", "BotFather" }
                        "."
                    }
                }
                if replacing() && info.linked {
                    p { class: "form-help", "После замены токена понадобится снова привязать чат." }
                }
                div { class: "gm-actions",
                    button { class: "qc-button qc-primary", r#type: "submit", disabled: controls_disabled || token.read().trim().is_empty(),
                        if busy() { "Проверяем токен…" } else if replacing() { "Сохранить токен" } else { "Подключить бота" }
                    }
                    if replacing() {
                        button { class: "qc-button", r#type: "button", disabled: busy(), onclick: move |_| { replacing.set(false); token.set(String::new()); }, "Отмена" }
                    }
                }
            }
        } else {
            div { class: "telegram-token-actions",
                button { class: "text-button", r#type: "button", disabled: busy(), onclick: move |_| replacing.set(true),
                    Icon { name: "key", size: 14 } "Заменить токен"
                }
            }
        }
        if let Some(message) = feedback() {
            p { class: "form-feedback failure", role: "alert", "{message}" }
        }
    }
}

#[component]
fn Pairing(
    state: ControlState,
    invite: Invitation,
    bot_url: String,
    onpoll: EventHandler<Bot>,
    onexpire: EventHandler<()>,
) -> Element {
    let mut error = use_signal(|| None::<String>);
    let until_ms = invite.until_ms;
    use_future(move || async move {
        loop {
            let remaining = until_ms - js_sys::Date::now();
            if remaining <= 0.0 {
                onexpire.call(());
                return;
            }
            TimeoutFuture::new(3000.min(remaining.ceil() as u32)).await;
            match api::get::<Bot>(state, ENDPOINT).await {
                Ok(bot) => {
                    let finished = bot.linked || !bot.enabled;
                    error.set(None);
                    onpoll.call(bot);
                    if finished {
                        return;
                    }
                }
                Err(message) => error.set(Some(message)),
            }
        }
    });
    let until = js_sys::Date::new(&until_ms.into());
    let clock = format!("{:02}:{:02}", until.get_hours(), until.get_minutes());
    let url = format!("{bot_url}?start={}", api::encoded(&invite.code));
    rsx! {
        div { class: "telegram-invitation",
            p { "Откройте бота и нажмите «Старт». Ссылка действует до {clock}." }
            a { class: "qc-button qc-primary", href: url, target: "_blank", rel: "noopener noreferrer",
                Icon { name: "send", size: 16 } "Открыть в Telegram"
            }
            details {
                summary { "Ввести команду вручную" }
                code { "/start {invite.code}" }
            }
            if let Some(message) = error() { p { class: "form-feedback failure", role: "status", "{message}" } }
        }
    }
}
