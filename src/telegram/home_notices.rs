//! Alert the paired owner when a published HA entity has stayed in a selected state.
use super::{commands::Reply, Action, Change, Controller, Error, Settings};
use crate::{
    api::ApiState,
    home_assistant::{
        controls::{self, ActionError},
        Device, Entity, Snapshot,
    },
};
use axum::http::StatusCode;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    source: String,
    entity_id: String,
    target: String,
    target_label: String,
    minutes: u16,
    action: Option<controls::Action>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Rule {
    id: String,
    spec: Draft,
    name: String,
    action_label: Option<String>,
    enabled: bool,
    enabled_at: i64,
    // HA's last_changed distinguishes two open-door episodes even across a Quasar restart.
    episode: Option<i64>,
    receipt: Option<String>,
    remind_at: Option<i64>,
    acted: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Rules(Vec<Rule>);

fn invalid(text: &'static str) -> Error {
    Error(StatusCode::UNPROCESSABLE_ENTITY, text)
}

fn entity<'a>(
    sources: &'a [Snapshot],
    source: &str,
    id: &str,
) -> Option<(&'a Snapshot, &'a Device, &'a Entity)> {
    let snapshot = sources
        .iter()
        .find(|s| !s.stale && s.grouping == "registry" && s.source == source)?;
    snapshot.devices.iter().find_map(|d| {
        d.entities
            .iter()
            .find(|e| e.id == id)
            .map(|e| (snapshot, d, e))
    })
}

fn display_name(source: &Snapshot, device: &Device, subject: &Entity) -> String {
    let mut duplicates = source
        .devices
        .iter()
        .filter(|d| {
            d.entities
                .iter()
                .any(|e| e.id != subject.id && e.name == subject.name)
        })
        .peekable();
    if duplicates.peek().is_none() {
        return subject.name.clone();
    }
    let mut name = subject.name.clone();
    if let Some(area) = &device.area {
        name.push_str(&format!(" · {area}"));
    }
    if duplicates.any(|d| d.area == device.area) {
        name.push_str(&format!(" ({})", subject.id));
    }
    name
}

fn key() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

impl Rules {
    pub(super) fn view(&self) -> Value {
        Value::Array(self.0.iter().map(|r| json!({
            "id":r.id,"name":r.name,"source":r.spec.source,"entity_id":r.spec.entity_id,
            "target_label":r.spec.target_label,"minutes":r.spec.minutes,"enabled":r.enabled,
            "action_label":r.action_label
        })).collect())
    }

    pub(super) fn resume(&mut self) {
        for rule in &mut self.0 {
            rule.restart();
        }
    }

    pub(super) async fn change(&mut self, api: &ApiState, change: Change) -> Result<(), Error> {
        if matches!(change.action, Action::AddHomeRule) {
            let draft = change
                .rule
                .ok_or(invalid("Выберите устройство и состояние."))?;
            if self.0.len() >= 32 {
                return Err(invalid("Можно добавить до 32 правил."));
            }
            if !(1..=1440).contains(&draft.minutes)
                || draft.target.trim().is_empty()
                || matches!(draft.target.as_str(), "unknown" | "unavailable")
                || draft.target.len() > 255
                || draft.target_label.trim().is_empty()
                || draft.target_label.chars().count() > 255
            {
                return Err(invalid("Укажите состояние и задержку от 1 до 1440 минут."));
            }
            if self.0.iter().any(|r| {
                r.spec.source == draft.source
                    && r.spec.entity_id == draft.entity_id
                    && r.spec.target == draft.target
                    && r.spec.minutes == draft.minutes
            }) {
                return Err(invalid(
                    "Уведомление для этого состояния и задержки уже есть.",
                ));
            }
            let sources = api.runtime.snapshot().mcp.dashboard().await;
            let (source, room, subject) = entity(&sources, &draft.source, &draft.entity_id).ok_or(
                invalid("Устройство недоступно в реестре Assist. Обновите список."),
            )?;
            let action_label = if let Some(action) = &draft.action {
                let (source, room, device) = entity(&sources, &action.source, &action.entity_id)
                    .ok_or(invalid("Устройство для действия недоступно в Assist."))?;
                let mut operation = action.clone();
                operation.operational_only = true;
                controls::prepare_entity(device, &operation).map_err(|err| match err {
                    ActionError::Invalid(msg) => invalid(msg),
                    _ => invalid("Действие недоступно."),
                })?;
                let control = device
                    .controls
                    .iter()
                    .find(|c| c.id == action.control)
                    .unwrap();
                let value = match control.kind {
                    "toggle" => {
                        if action.value == true {
                            "Включить".to_owned()
                        } else {
                            "Выключить".to_owned()
                        }
                    }
                    "select" => control
                        .options
                        .iter()
                        .find(|o| action.value == o.value)
                        .unwrap()
                        .label
                        .clone(),
                    _ => format!(
                        "{} · {} {}",
                        control.label,
                        action.value,
                        control.unit.as_deref().unwrap_or("")
                    )
                    .trim()
                    .to_owned(),
                };
                Some(format!("{} · {value}", display_name(source, room, device)))
            } else {
                None
            };
            self.0.push(Rule {
                name: display_name(source, room, subject),
                id: key(),
                spec: draft,
                action_label,
                enabled: true,
                enabled_at: Utc::now().timestamp_micros(),
                episode: None,
                receipt: None,
                remind_at: None,
                acted: false,
            });
        } else {
            let i = self
                .0
                .iter()
                .position(|r| Some(&r.id) == change.rule_id.as_ref())
                .ok_or(invalid("Правило уже удалено. Обновите настройки."))?;
            if matches!(change.action, Action::RemoveHomeRule) {
                self.0.remove(i);
            } else {
                let enabled = change
                    .enabled
                    .ok_or(invalid("Укажите, включено ли правило."))?;
                if self.0[i].enabled != enabled {
                    self.0[i].enabled = enabled;
                    self.0[i].restart();
                }
            }
        }
        Ok(())
    }
}

impl Rule {
    fn restart(&mut self) {
        self.enabled_at = Utc::now().timestamp_micros();
        self.receipt = None;
        self.remind_at = None;
        self.episode = None;
    }

    fn current(&self, sources: &[Snapshot]) -> Option<i64> {
        let (_, _, e) = entity(sources, &self.spec.source, &self.spec.entity_id)?;
        (self.enabled && e.state == self.spec.target).then_some(e.last_changed?.timestamp_micros())
    }

    fn scheduled(&self, sources: &[Snapshot]) -> Option<(i64, i64)> {
        let episode = self.current(sources)?;
        let due = if self.episode == Some(episode) {
            self.remind_at?
        } else {
            episode.max(self.enabled_at) + i64::from(self.spec.minutes) * 60_000_000
        };
        Some((episode, due))
    }
}

pub(super) async fn watch(ctx: &Controller) {
    loop {
        let wake = ctx.notifications_changed.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();
        let mut delay = Duration::from_secs(30);
        if let Ok((_, settings)) = ctx.read().await {
            if let Some(chat) = settings.chat.filter(|_| {
                settings.enabled && settings.notifications.home.0.iter().any(|r| r.enabled)
            }) {
                delay = Duration::from_secs(8);
                let mcp = &ctx.api.runtime.snapshot().mcp;
                let watched: std::collections::BTreeSet<_> = settings
                    .notifications
                    .home
                    .0
                    .iter()
                    .filter(|r| r.enabled)
                    .map(|r| r.spec.source.as_str())
                    .collect();
                let sources: Vec<_> = futures_util::future::join_all(
                    watched
                        .into_iter()
                        .map(|source| mcp.dashboard_source(source, false)),
                )
                .await
                .into_iter()
                .flatten()
                .collect();
                for rule in &settings.notifications.home.0 {
                    if let Some((_, due)) = rule.scheduled(&sources) {
                        let remaining = due - Utc::now().timestamp_micros();
                        if remaining <= 0 {
                            deliver(ctx, chat, &settings.epoch, &rule.id).await;
                        } else {
                            delay = delay.min(Duration::from_micros(remaining as u64));
                        }
                    }
                }
            }
        }
        tokio::select! {
            _ = &mut wake => {},
            _ = tokio::time::sleep(delay) => {},
        }
    }
}

async fn deliver(ctx: &Controller, chat: i64, epoch: &str, id: &str) {
    let _edit = ctx.edits.lock().await;
    let Ok((old, mut s)) = ctx.read().await else {
        return;
    };
    if !s.enabled || s.chat != Some(chat) || s.epoch != epoch {
        return;
    }
    let Some(rule) = s.notifications.home.0.iter_mut().find(|r| r.id == id) else {
        return;
    };
    let Some(source) = ctx
        .api
        .runtime
        .snapshot()
        .mcp
        .dashboard_source(&rule.spec.source, true)
        .await
    else {
        return;
    };
    let Some((episode, _)) = rule
        .scheduled(std::slice::from_ref(&source))
        .filter(|(_, due)| *due <= Utc::now().timestamp_micros())
    else {
        return;
    };
    let receipt = key();
    let mut reply = Reply::new(format!(
        "{} · {}\nСостояние сохраняется не менее {} мин.",
        rule.name, rule.spec.target_label, rule.spec.minutes
    ));
    if let Some(label) = &rule.action_label {
        reply.row(&[(
            &label.chars().take(60).collect::<String>(),
            &format!("/hanotice act {receipt}"),
        )]);
    }
    reply.row(&[(
        "Напомнить через 10 минут",
        &format!("/hanotice later {receipt}"),
    )]);
    rule.episode = Some(episode);
    rule.receipt = Some(receipt);
    rule.remind_at = None;
    rule.acted = false;
    // Claim delivery before sending. An ambiguous Telegram timeout must not duplicate the alert.
    if ctx.store(&old, &s).await.is_err() {
        return;
    }
    if let Err(error) = ctx.bot.send(&s.token, chat, reply).await {
        *ctx.issue.lock().unwrap() = Some(error.message);
        if let Some(seconds) = error.rate_limit {
            let claimed = Some(json!(&s));
            let rule = s
                .notifications
                .home
                .0
                .iter_mut()
                .find(|r| r.id == id)
                .unwrap();
            rule.receipt = None;
            rule.remind_at = Some(
                Utc::now().timestamp_micros().saturating_add(
                    i64::try_from(seconds)
                        .unwrap_or(i64::MAX)
                        .saturating_mul(1_000_000),
                ),
            );
            let _ = ctx.store(&claimed, &s).await;
        }
    }
}

pub(super) async fn respond(ctx: &Controller, settings: &mut Settings, args: &str) -> Reply {
    let stale = "Состояние изменилось или это уведомление больше не активно.";
    let Some((command, receipt)) = args.split_once(' ') else {
        return Reply::new(stale);
    };
    let Some(rule) = settings
        .notifications
        .home
        .0
        .iter_mut()
        .find(|r| r.enabled && r.receipt.as_deref() == Some(receipt))
    else {
        return Reply::new(stale);
    };
    let Some(source) = ctx
        .api
        .runtime
        .snapshot()
        .mcp
        .dashboard_source(&rule.spec.source, true)
        .await
    else {
        return Reply::new(stale);
    };
    if rule.episode.is_none() || rule.current(std::slice::from_ref(&source)) != rule.episode {
        return Reply::new(stale);
    }
    match command {
        "later" => {
            rule.remind_at
                .get_or_insert_with(|| Utc::now().timestamp_micros() + 600_000_000);
            Reply::new("Напомню через 10 минут, если состояние сохранится.")
        }
        "act" if !rule.acted => {
            let Some(mut action) = rule.spec.action.clone() else {
                return Reply::new(stale);
            };
            action.operational_only = true;
            let result = ctx
                .api
                .runtime
                .snapshot()
                .mcp
                .dashboard_action(&action)
                .await;
            // Only an explicit refusal before the service call is safe to retry.
            rule.acted = matches!(result, Ok(()) | Err(ActionError::Unconfirmed));
            Reply::new(match result {
                Ok(()) => "Home Assistant принял команду.",
                Err(ActionError::Invalid(msg)) => msg,
                Err(ActionError::Unavailable) => {
                    "Home Assistant недоступен. Команда не отправлена."
                }
                Err(ActionError::Unconfirmed) => {
                    "Проверьте устройство: Home Assistant не подтвердил отправку."
                }
            })
        }
        "act" => Reply::new("Действие для этого уведомления уже запрошено."),
        _ => Reply::new(stale),
    }
}
