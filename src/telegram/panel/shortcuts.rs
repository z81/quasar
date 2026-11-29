use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};

use super::Panel;
use crate::telegram::{
    access::Grants,
    commands::{split, Reply},
};

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::telegram) struct Shortcut {
    pub id: String,
    pub label: String,
    pub duid: String,
    pub command: String,
}

impl Shortcut {
    fn new(label: &str, duid: &str, command: &str) -> Self {
        Self {
            id: URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes()),
            label: label
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(45)
                .collect(),
            duid: duid.into(),
            command: command.into(),
        }
    }

    pub(super) fn available(&self, duid: &str, grants: &Grants) -> bool {
        let (cmd, args) = split(&self.command);
        self.duid == duid && grants.station(duid) && grants.command(cmd, args)
    }
}

fn reusable(cmd: &str, args: &str) -> bool {
    let (section, rest) = split(args);
    let (op, value) = split(rest);
    match cmd {
        "/play" | "/pause" | "/stop" | "/previous" | "/next" => args.is_empty(),
        "/radio" | "/generate" | "/timer" | "/say" | "/volume" => !args.is_empty(),
        "/home" => section == "set" && !value.is_empty(),
        "/music" => match section {
            "spotify" => matches!(op, "play" | "enqueue" | "findplay") && !value.is_empty(),
            "ai" => {
                matches!(op, "listen" | "playlist" | "air" | "radio" | "generate")
                    && !value.is_empty()
            }
            "books" => matches!(op, "play" | "go") && !value.is_empty(),
            "sleep" => !rest.is_empty(),
            _ => false,
        },
        "/anim" => {
            matches!(
                section,
                "text" | "frame" | "preset" | "native" | "ring" | "logo" | "display"
            ) && !rest.is_empty()
        }
        _ => false,
    }
}

impl Panel {
    // Offer actions the preceding card actually exposed. Store their full payload server-side.
    pub(in crate::telegram) fn capture(&mut self, reply: &mut Reply, duid: &str, grants: &Grants) {
        self.candidates.clear();
        for (label, raw) in reply.keyboard.iter().flatten() {
            let (cmd, args) = split(raw);
            if reusable(cmd, args) && grants.command(cmd, args) && self.candidates.len() < 24 {
                let name = if cmd == "/home" && args.starts_with("set ") {
                    format!(
                        "{} · {label}",
                        reply.text.lines().nth(1).unwrap_or("Устройство")
                    )
                } else {
                    label.clone()
                };
                self.candidates.push(Shortcut::new(&name, duid, raw));
            }
        }
        if !self.candidates.is_empty() {
            reply.row(&[("＋ На главный экран", "/quick pick")]);
        }
    }

    pub(in crate::telegram) fn shortcut(
        &self,
        id: &str,
        duid: &str,
        grants: &Grants,
    ) -> Option<&str> {
        self.shortcuts
            .iter()
            .find(|p| p.id == id && p.available(duid, grants))
            .map(|p| p.command.as_str())
    }

    pub(in crate::telegram) fn customize(
        &mut self,
        args: &str,
        duid: &str,
        grants: &Grants,
    ) -> Result<Reply, String> {
        let (action, value) = split(args);
        let mut r = match action {
            "" => {
                let mut r = Reply::new("Быстрые кнопки\nОткройте устройство, трек или таймер и нажмите «＋ На главный экран». Для своей команды отправьте, например:\n/quick add Моё радио | /radio спокойный джаз");
                if grants.command("/timer", "10") {
                    r.row(&[("＋ Таймер на 10 минут", "/quick timer")]);
                }
                if grants.command("/radio", "для работы") {
                    r.row(&[("＋ Радио для работы", "/quick radio")]);
                }
                for p in self.shortcuts.iter().filter(|p| p.available(duid, grants)) {
                    r.keyboard.push(vec![
                        (format!("✎ {}", p.label), format!("/quick name {}", p.id)),
                        ("Убрать".into(), format!("/quick remove {}", p.id)),
                    ]);
                }
                r.row(&[("Выбрать действие в разделе", "/sections")]);
                r
            }
            "pick" => {
                let mut r = Reply::new("Какую кнопку добавить на главный экран?");
                for c in self.candidates.iter().filter(|p| p.available(duid, grants)) {
                    r.keyboard
                        .push(vec![(c.label.clone(), format!("/quick save {}", c.id))]);
                }
                if r.keyboard.is_empty() {
                    return Err("Откройте карточку и выберите «＋ На главный экран».".into());
                }
                r
            }
            "name" => {
                let (id, name) = split(value);
                let pin = self
                    .shortcuts
                    .iter_mut()
                    .find(|p| p.id == id && p.available(duid, grants))
                    .ok_or("Эта кнопка недоступна.")?;
                if name.is_empty() {
                    Reply::new(format!("Текущее название — «{}». Скопируйте команду и добавьте своё название.\n/quick name {id} Новое название", pin.label))
                } else {
                    if name.chars().count() > 45 || name.chars().any(char::is_control) {
                        return Err("Название должно занимать одну строку, до 45 символов.".into());
                    }
                    pin.label = name.into();
                    Reply::new(format!("Кнопка переименована в «{name}»."))
                }
            }
            "remove" => {
                let index = self
                    .shortcuts
                    .iter()
                    .position(|p| p.id == value && p.duid == duid)
                    .ok_or("Эта кнопка уже удалена.")?;
                let pin = self.shortcuts.remove(index);
                Reply::new(format!("«{}» убрана с главного экрана.", pin.label))
            }
            "timer" | "radio" | "add" | "save" => {
                let pin = match action {
                    "save" => self
                        .candidates
                        .iter()
                        .find(|p| p.id == value && p.duid == duid)
                        .cloned()
                        .ok_or("Этот список устарел. Откройте карточку заново.")?,
                    "timer" => Shortcut::new("Таймер на 10 минут", duid, "/timer 10"),
                    "radio" => Shortcut::new(
                        "Радио для работы",
                        duid,
                        "/radio спокойная музыка для работы",
                    ),
                    _ => {
                        let (label, raw) = value
                            .split_once('|')
                            .ok_or("Формат: /quick add Название | /команда")?;
                        let raw = raw.trim();
                        if label.trim().is_empty()
                            || label.trim().chars().count() > 45
                            || raw.chars().count() > 1000
                        {
                            return Err("Название — от 1 до 45 символов, команда — до 1000.".into());
                        }
                        Shortcut::new(label, duid, raw)
                    }
                };
                let (cmd, args) = split(&pin.command);
                if !reusable(cmd, args) || !pin.available(duid, grants) {
                    return Err("Эту команду нельзя добавить на ваш пульт.".into());
                }
                if let Some(old) = self
                    .shortcuts
                    .iter_mut()
                    .find(|p| p.duid == duid && p.command == pin.command)
                {
                    old.label = pin.label.clone();
                } else {
                    if self.shortcuts.len() >= 24 {
                        return Err("На пульте уже 24 кнопки. Сначала уберите одну.".into());
                    }
                    self.shortcuts.push(pin.clone());
                }
                Reply::new(format!("«{}» на главном экране.", pin.label))
            }
            _ => return Err("Откройте /shortcuts для управления кнопками.".into()),
        };
        r.row(&[("‹ Пульт", "/menu")]);
        Ok(r)
    }
}
