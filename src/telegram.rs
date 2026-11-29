//! A private Telegram controller paired from the Quasar panel by its owner or bot token holder.
mod access;
mod animations;
mod bot;
mod chat;
mod commands;
mod events;
mod favorites;
mod home;
mod intercom;
mod home_notices;
mod media;
mod music;
mod notifications;
mod overview;
mod panel;
mod scenes;
mod station;
mod voice;

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, Notify};

use crate::{
    api::ApiState,
    auth::{self, AuthManager},
};
use bot::{Bot, Update};

const KEY: &str = "telegram-controller:v1";
const PAIR_TTL: i64 = 600;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    token: String,
    username: Option<String>,
    enabled: bool,
    chat: Option<i64>,
    notifications: notifications::Preferences,
    members: std::collections::BTreeMap<i64, access::Member>,
    panels: std::collections::BTreeMap<i64, panel::Panel>,
    intercom: std::collections::BTreeMap<i64, intercom::Prompt>,
    selected: Option<String>,
    pair: Option<Pair>,
    epoch: String,
    offset: i64,
    updated: i64,
}

impl Settings {
    fn selected_for(&self, chat: i64) -> Option<&str> {
        if self.chat == Some(chat) {
            self.selected.as_deref()
        } else {
            self.members.get(&chat).and_then(|m| m.selected.as_deref())
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Pair {
    hash: String,
    expires: i64,
}

struct Controller {
    voice_choices: voice::Choices,
    automations: Arc<crate::automations::AutomationState>,
    api: Arc<ApiState>,
    auth: Arc<AuthManager>,
    bot: Bot,
    edits: AsyncMutex<()>,
    notifications_changed: Notify,
    changed: Notify,
    issue: Mutex<Option<&'static str>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    action: Action,
    token: Option<String>,
    current_token: Option<String>,
    event: Option<notifications::Event>,
    enabled: Option<bool>,
    rule: Option<home_notices::Draft>,
    rule_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Configure,
    Enable,
    Disable,
    Pair,
    Unlink,
    Notification,
    AddHomeRule,
    RemoveHomeRule,
    EnableHomeRule,
}

pub fn router(
    api: Arc<ApiState>,
    auth: Arc<AuthManager>,
    automations: Arc<crate::automations::AutomationState>,
) -> Router {
    let state = Arc::new(Controller {
        voice_choices: Default::default(),
        automations,
        api,
        auth,
        bot: Bot::new(),
        edits: Default::default(),
        notifications_changed: Notify::new(),
        changed: Notify::new(),
        issue: Mutex::new(None),
    });
    tokio::spawn(poll(state.clone()));
    tokio::spawn(panel::refresh_loop(state.clone()));
    tokio::spawn(notifications::run(state.clone()));
    Router::new()
        .route("/settings/telegram", get(settings).post(change))
        .layer(axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                // The global open-panel mode bypasses bearer authentication. Telegram management
                // is browser-only even before an owner password is configured.
                if request
                    .headers()
                    .contains_key(axum::http::header::AUTHORIZATION)
                {
                    return Error(
                        StatusCode::FORBIDDEN,
                        "Управление Telegram доступно из веб-пульта",
                    )
                    .into_response();
                }
                next.run(request).await
            },
        ))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(state)
}

struct Error(StatusCode, &'static str);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

impl From<bot::Failure> for Error {
    fn from(f: bot::Failure) -> Self {
        Self(StatusCode::BAD_GATEWAY, f.message)
    }
}

fn database() -> Error {
    Error(
        StatusCode::SERVICE_UNAVAILABLE,
        "Хранилище настроек Telegram недоступно",
    )
}

impl Controller {
    async fn read(&self) -> Result<(Option<Value>, Settings), Error> {
        let raw = self
            .api
            .storage
            .get_control_value(KEY)
            .await
            .map_err(|_| database())?;
        let settings = match raw.as_ref() {
            Some(value) => serde_json::from_value(value.clone()).map_err(|_| database())?,
            None => Settings::default(),
        };
        Ok((raw, settings))
    }

    async fn store(&self, previous: &Option<Value>, settings: &Settings) -> Result<(), Error> {
        let value = json!(settings);
        let saved = match previous {
            Some(old) => {
                self.api
                    .storage
                    .compare_control_value(KEY, old, &value)
                    .await
            }
            None => self.api.storage.insert_control_value(KEY, &value).await,
        }
        .map_err(|_| database())?;
        if !saved {
            return Err(Error(
                StatusCode::CONFLICT,
                "Настройки Telegram изменились. Повторите действие.",
            ));
        }
        Ok(())
    }

    fn view(&self, s: &Settings) -> Value {
        json!({"configured":!s.token.is_empty(),"enabled":s.enabled,"linked":s.chat.is_some(),
            "home_rules":s.notifications.home.view(), "notifications":s.notifications.view(),"username":s.username,"status":*self.issue.lock().unwrap()})
    }

    async fn wait(&self, seconds: u64) {
        tokio::select! {
            _ = self.changed.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(seconds)) => {},
        }
    }
}

async fn settings(State(ctx): State<Arc<Controller>>, headers: HeaderMap) -> Response {
    if let Err(e) = auth::require_device_session(&ctx.auth, &headers).await {
        return e;
    }
    match ctx.read().await {
        Ok((_, settings)) => Json(ctx.view(&settings)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn change(
    State(ctx): State<Arc<Controller>>,
    headers: HeaderMap,
    Json(change): Json<Change>,
) -> Response {
    let owner = match auth::panel_editor_is_owner(&ctx.auth, &headers).await {
        Ok(owner) => owner,
        Err(e) => return e,
    };
    match apply(&ctx, change, owner).await {
        Ok(view) => Json(view).into_response(),
        Err(e) => e.into_response(),
    }
}

fn valid_token(token: &str) -> bool {
    token.split_once(':').is_some_and(|(id, key)| {
        (1..=20).contains(&id.len())
            && id.bytes().all(|b| b.is_ascii_digit())
            && (20..=128).contains(&key.len())
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    })
}

async fn apply(ctx: &Controller, change: Change, owner: bool) -> Result<Value, Error> {
    let _edit = ctx.edits.lock().await;
    let (old, mut s) = ctx.read().await?;
    if !owner && !s.token.is_empty() {
        let proof = change.current_token.as_deref().unwrap_or_default().trim();
        if !auth::equal_hash(&auth::secret_hash(proof), &auth::secret_hash(&s.token)) {
            return Err(Error(
                StatusCode::FORBIDDEN,
                "Для изменения бота в открытом пульте введите его текущий токен BotFather",
            ));
        }
    }
    let mut plain_code = None;

    match change.action {
        Action::AddHomeRule | Action::RemoveHomeRule | Action::EnableHomeRule => {
            if s.chat.is_none() {
                return Err(Error(StatusCode::CONFLICT, "Сначала привяжите владельца бота"));
            }
            s.notifications.home.change(&ctx.api, change).await?;
            ctx.store(&old, &s).await?;
            ctx.notifications_changed.notify_waiters();
            return Ok(ctx.view(&s));
        }
        Action::Notification => {
            if s.chat.is_none() {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Сначала привяжите владельца бота",
                ));
            }
            let (Some(event), Some(enabled)) = (change.event, change.enabled) else {
                return Err(Error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Выберите тип уведомления",
                ));
            };
            s.notifications.set(event, enabled);
            ctx.store(&old, &s).await?;
            ctx.notifications_changed.notify_waiters();
            return Ok(ctx.view(&s));
        }
        Action::Configure => {
            let token = change.token.as_deref().unwrap_or_default().trim();
            if !valid_token(token) {
                return Err(Error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Проверьте формат токена BotFather",
                ));
            }
            if s.token == token && s.enabled {
                return Ok(ctx.view(&s));
            }
            let username = ctx.bot.username(token).await?;
            let offset = ctx.bot.clear_queue(token).await?;
            if s.token != token {
                s.chat = None;
                s.notifications = Default::default();
                s.members.clear();
                s.panels.clear();
                s.intercom.clear();
                ctx.voice_choices.clear_all();
                s.selected = None;
            }
            s.token = token.to_owned();
            s.username = Some(username);
            s.offset = offset;
            s.updated = Utc::now().timestamp();
            s.enabled = true;
            s.notifications.resume();
            s.pair = None;
        }
        Action::Enable => {
            if s.enabled {
                return Ok(ctx.view(&s));
            }
            if s.token.is_empty() {
                return Err(Error(StatusCode::CONFLICT, "Сначала добавьте токен бота"));
            }
            s.username = Some(ctx.bot.username(&s.token).await?);
            s.offset = ctx.bot.clear_queue(&s.token).await?;
            s.updated = Utc::now().timestamp();
            s.enabled = true;
            s.notifications.resume();
        }
        Action::Disable => {
            s.intercom.clear();
            s.enabled = false;
            s.pair = None;
        }
        Action::Pair => {
            if !s.enabled || s.chat.is_some() {
                return Err(Error(
                    StatusCode::CONFLICT,
                    "Для привязки нужен включённый бот со свободным чатом",
                ));
            }
            let code = uuid::Uuid::new_v4().simple().to_string();
            s.pair = Some(Pair {
                hash: auth::secret_hash(&code),
                expires: Utc::now().timestamp() + PAIR_TTL,
            });
            plain_code = Some(code);
        }
        Action::Unlink => {
            s.intercom.clear();
            s.notifications = Default::default();
            s.chat = None;
            s.members.clear();
            s.panels.clear();
            ctx.voice_choices.clear_all();
            s.selected = None;
            s.pair = None;
        }
    }
    s.epoch = uuid::Uuid::new_v4().simple().to_string();
    ctx.store(&old, &s).await?;
    *ctx.issue.lock().unwrap() = None;
    ctx.changed.notify_one();
    ctx.notifications_changed.notify_waiters();
    let mut view = ctx.view(&s);
    if let Some(code) = plain_code {
        view["pair_code"] = json!(code);
        view["expires_in"] = json!(PAIR_TTL);
    }
    Ok(view)
}

async fn poll(ctx: Arc<Controller>) {
    // Recover first contacts after downtime without replaying player commands or admin decisions.
    let mut reconnect = true;
    let mut last_poll = Instant::now();
    let mut menu_token = None;
    loop {
        let Ok((_, s)) = ctx.read().await else {
            ctx.wait(5).await;
            continue;
        };
        if !s.enabled {
            menu_token = None;
            reconnect = false; // Enabling clears pending Telegram updates before saving.
            last_poll = Instant::now();
            ctx.wait(30).await;
            continue;
        }
        if menu_token.as_deref() != Some(s.token.as_str()) {
            ctx.bot.menu(&s.token).await;
            menu_token = Some(s.token.clone());
        }
        let stale = Utc::now().timestamp() - s.updated > 6 * 86400;
        let offset = if stale { 0 } else { s.offset };
        let recovering = reconnect || last_poll.elapsed() > Duration::from_secs(90);
        let result = tokio::select! {
            _ = ctx.changed.notified() => continue,
            result = ctx.bot.updates(&s.token, offset, if recovering { 0 } else { 25 }) => result,
        };
        match result {
            Ok(updates) => {
                *ctx.issue.lock().unwrap() = None;
                reconnect = recovering && updates.len() == 25;
                for update in updates {
                    if process(&ctx, &s.epoch, update, recovering).await.is_err() {
                        reconnect = recovering;
                        *ctx.issue.lock().unwrap() =
                            Some("Не удалось сохранить состояние команды Telegram");
                        ctx.wait(2).await;
                        break;
                    }
                }
                last_poll = Instant::now();
            }
            Err(e) => {
                *ctx.issue.lock().unwrap() = Some(e.message);
                ctx.wait(e.retry).await;
            }
        }
    }
}

fn addressed<'a>(text: &'a str, username: Option<&str>) -> Option<std::borrow::Cow<'a, str>> {
    let text = text.trim();
    let first = text.split_whitespace().next()?;
    if !first.starts_with('/') {
        return Some(text.into());
    }
    if let Some((command, name)) = first.split_once('@') {
        if !username.is_some_and(|ours| ours.eq_ignore_ascii_case(name)) {
            return None;
        }
        return Some(format!("{command}{}", &text[first.len()..]).into());
    }
    Some(text.into())
}

async fn process(
    ctx: &Controller,
    epoch: &str,
    update: Update,
    recovering: bool,
) -> Result<(), Error> {
    let _edit = ctx.edits.lock().await;
    let (old, mut s) = ctx.read().await?;
    if !s.enabled || s.epoch != epoch {
        return Ok(());
    }
    let now = Utc::now().timestamp();
    if now - s.updated < 6 * 86400 && update.update_id < s.offset {
        return Ok(());
    }
    // Claim this update durably before an operation that can ring a speaker or create an alarm.
    // A second poller or a restart must not replay it.
    s.offset = update.update_id + 1;
    s.updated = now;
    let input = update.input(recovering).filter(|i| {
        !recovering
            || (i.callback.is_none()
                && s.chat.is_some_and(|owner| i.chat != owner)
                && !s.members.contains_key(&i.chat))
    });
    let mut command = input
        .as_ref()
        .and_then(|i| addressed(i.text, s.username.as_deref()));
    let mut first_pair = false;
    if let (Some(i), Some(text)) = (&input, &command) {
        if s.chat.is_none()
            && i.callback.is_none()
            && text.strip_prefix("/start ").is_some_and(|code| {
                s.pair.as_ref().is_some_and(|p| {
                    p.expires > now && auth::equal_hash(&p.hash, &auth::secret_hash(code))
                })
            })
        {
            first_pair = true;
            s.chat = Some(i.chat);
            s.pair = None;
            command = Some("/start".into());
        }
    }
    let admission = match (&input, &command) {
        (Some(i), Some(text)) => {
            access::admit(
                &mut s,
                &ctx.api,
                i.chat,
                i.display_name(),
                text,
                i.callback.is_some(),
            )
            .await
        }
        _ => access::Admission::Replies(vec![]),
    };
    let recording = match (&admission, &input) {
        (access::Admission::Command, Some(i)) => intercom::claim(&mut s, i),
        _ => None,
    };
    ctx.store(&old, &s).await?;
    let Some(i) = input else {
        return Ok(());
    };
    if let Some(id) = i.callback {
        ctx.bot.ack(&s.token, id).await;
    }
    let claimed = Some(json!(&s));
    match admission {
        access::Admission::Replies(replies) => {
            chat::send_access_replies(ctx, &mut s, &i, update.callback_message_id(), replies).await
        }
        access::Admission::Command => {
            if let Some(grants) = access::grants(&s, i.chat) {
                chat::respond(
                    ctx,
                    &mut s,
                    &i,
                    update.callback_message_id(),
                    &grants,
                    command.as_deref().unwrap_or("/menu"),
                    first_pair,
                    recording,
                )
                .await;
            }
        }
    }
    if claimed != Some(json!(&s)) {
        ctx.store(&claimed, &s).await?;
    }
    Ok(())
}
