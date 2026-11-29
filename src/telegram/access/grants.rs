//! Station and feature permissions, shared by menus and command dispatch.
use std::collections::BTreeSet;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::automations::model::{Action, Condition, Document};
use crate::telegram::commands::split;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Feature {
    Music,
    Lights,
    Schedule,
    Home,
    Assistant,
    History,
    Diagnostics,
    Scenes,
}

impl Feature {
    pub(super) const ALL: [(Self, &'static str, &'static str); 8] = [
        (Self::Music, "music", "Музыка"),
        (Self::Lights, "lights", "Подсветка и дисплей"),
        (Self::Schedule, "schedule", "Расписание"),
        (Self::Home, "home", "Умный дом"),
        (Self::Assistant, "assistant", "Алиса и погода · интерком"),
        (Self::History, "history", "История реплик"),
        (Self::Diagnostics, "diag", "Диагностика и Bluetooth"),
        (Self::Scenes, "scenes", "Сценарии"),
    ];
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::telegram) struct Grants {
    // None is the explicit grant to all current and future stations.
    pub(super) stations: Option<BTreeSet<String>>,
    pub(super) features: BTreeSet<Feature>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::telegram) expires_at: Option<i64>,
}

impl Grants {
    pub(super) fn full() -> Self {
        Self {
            expires_at: None,
            stations: None,
            features: Feature::ALL
                .iter()
                .map(|(feature, _, _)| *feature)
                .collect(),
        }
    }

    pub(super) fn guest() -> Self {
        Self {
            expires_at: None,
            stations: Some(BTreeSet::new()),
            features: BTreeSet::from([Feature::Music, Feature::Lights]),
        }
    }

    pub(in crate::telegram) fn current(&self) -> bool {
        self.expires_at
            .is_none_or(|until| until > Utc::now().timestamp())
    }

    pub(in crate::telegram) fn station(&self, duid: &str) -> bool {
        self.current()
            && !duid.is_empty()
            && duid != "all"
            && self.stations.as_ref().is_none_or(|ids| ids.contains(duid))
    }

    pub(in crate::telegram) fn button(&self, data: &str) -> bool {
        let data = if let Some(tagged) = data.strip_prefix('~') {
            split(tagged).1
        } else {
            data
        };
        let (cmd, args) = split(data);
        self.command(cmd, args)
    }

    pub(in crate::telegram) fn command(&self, cmd: &str, args: &str) -> bool {
        use Feature::*;
        if !self.current() {
            return false;
        }
        let (op, rest) = split(args);
        match cmd {
            "/start" | "/menu" | "/sections" | "/panel" | "/pinpanel" | "/help" | "/device"
            | "/devices" | "/shortcuts" | "/quick" | "/voice" => true,
            // Favorites, voice, and shortcuts must also authorize their resolved command.
            "/fav" | "/favorites" => self.has(Music) || self.has(Assistant),
            "/vsource" | "/panelvol" | "/music" | "/status" | "/book" | "/volume" | "/play"
            | "/pause" | "/stop" | "/next" | "/previous" | "/generate" | "/radio" | "/keep" => {
                self.has(Music)
            }
            "/anim" => self.has(Lights) && (op != "widget" || self.has(Home)),
            "/home" => self.has(Home),
            "/intercom" | "/ask" | "/say" | "/weather" => self.has(Assistant),
            "/history" => self.has(History),
            "/scenes" => self.has(Scenes) && (op != "history" || self.has(History)),
            "/station" => {
                self.has(Diagnostics)
                    && (op != "logs" || rest != "server" || self.stations.is_none())
            }
            "/alarms" | "/alarm" | "/reminders" | "/remind" | "/timers" | "/timer" | "/silence"
            | "/snooze" => self.has(Schedule),
            "/ev" => {
                self.has(Schedule)
                    && match op {
                        "ai" | "m" | "sp" | "listen" => self.has(Music),
                        "cals" | "mc" | "cal" => self.has(Home),
                        _ => true,
                    }
            }
            _ => false,
        }
    }

    fn has(&self, feature: Feature) -> bool {
        self.features.contains(&feature)
    }

    pub(in crate::telegram) fn all_scene_steps(&self) -> bool {
        use Feature::*;
        [Scenes, Assistant, Music, Lights, Diagnostics]
            .into_iter()
            .all(|f| self.has(f))
    }

    pub(in crate::telegram) fn scene(&self, document: &Document, id: &str) -> bool {
        self.has(Feature::Scenes)
            && document.telegram_allowed_by(id, |step| match step {
                Action::Volume { .. } => self.has(Feature::Music),
                Action::Animation { .. } | Action::Light { .. } => self.has(Feature::Lights),
                Action::Speech { .. } => self.has(Feature::Assistant),
                Action::If {
                    condition: Condition::Dnd { .. },
                } => self.has(Feature::Diagnostics),
                // The document walker validates nested scenarios and rejects arbitrary text commands.
                Action::If { .. }
                | Action::Stop
                | Action::Scenario { .. }
                | Action::Delay { .. } => true,
                Action::Command { .. } => false,
            })
    }
}
