//! Admission to private chats. The owner is established by the web panel's one-time link.
mod editor;
mod expiry;
mod grants;
pub(super) use grants::Grants;

use crate::api::ApiState;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{commands::Reply, Settings};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Pending,
    Approved,
    Blocked,
    Expired,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Member {
    name: String,
    role: Role,
    ticket: String,
    pub selected: Option<String>,
    // Missing in the original format: previously approved members retain all operational access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grants: Option<Grants>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    draft: Option<Grants>,
    #[serde(default)]
    term: expiry::Term,
}

impl Member {
    fn effective_role(&self) -> Role {
        if self.role == Role::Approved && self.grants.as_ref().is_some_and(|g| !g.current()) {
            Role::Expired
        } else {
            self.role
        }
    }
}

type Members = BTreeMap<i64, Member>;

pub(super) enum Admission {
    Command,
    Replies(Vec<(i64, Reply)>),
}

fn ticket() -> String {
    URL_SAFE_NO_PAD.encode(uuid::Uuid::new_v4().as_bytes())
}

fn review(id: i64, member: &Member) -> Reply {
    let mut reply = Reply::new(format!("{}\nTelegram ID {}", member.name, id));
    let actions: &[(&str, &str)] = match member.effective_role() {
        Role::Pending => {
            reply.text.insert_str(0, "Заявка на доступ к Quasar\n");
            &[("Одобрить…", "allow"), ("Отклонить", "block")]
        }
        Role::Approved => {
            let until = member.grants.as_ref().and_then(|g| g.expires_at);
            reply.text.push_str(&format!(
                "\nСрок · {}",
                expiry::label(until, chrono_tz::UTC)
            ));
            &[("Изменить права", "edit"), ("Отозвать доступ", "revoke")]
        }
        Role::Expired => {
            reply.text.push_str("\nСрок доступа истёк.");
            &[("Продлить доступ", "allow")]
        }
        Role::Blocked => &[("Разрешить доступ", "allow")],
    };
    reply.keyboard.push(
        actions
            .iter()
            .map(|(label, act)| (label.to_string(), format!("/users {act} {}", member.ticket)))
            .collect(),
    );
    reply
}

fn list(members: &Members, category: &str, offset: &str) -> Reply {
    let (role, heading) = match category {
        "approved" => (Role::Approved, "С доступом"),
        "blocked" => (Role::Blocked, "Без доступа"),
        _ => (Role::Pending, "Заявки на доступ"),
    };
    let mut group = members
        .iter()
        .filter(|(_, m)| {
            m.effective_role() == role
                || (role == Role::Blocked && m.effective_role() == Role::Expired)
        })
        .peekable();
    let count = group.clone().count();
    let page = offset
        .parse::<usize>()
        .unwrap_or_default()
        .min(count.saturating_sub(1) / 7);
    let mut reply = Reply::new(format!("{heading} · {count}"));
    for (id, m) in (&mut group).skip(page * 7).take(7) {
        reply.keyboard.push(vec![(
            format!("{} · {id}", m.name),
            format!("/users view {}", m.ticket),
        )]);
    }
    let mut nav = Vec::new();
    if page > 0 {
        nav.push(("← Назад".into(), format!("/users {category} {}", page - 1)));
    }
    if group.peek().is_some() {
        nav.push(("Дальше →".into(), format!("/users {category} {}", page + 1)));
    }
    if !nav.is_empty() {
        reply.keyboard.push(nav);
    }
    reply.row(&[
        ("Заявки", "/users pending"),
        ("С доступом", "/users approved"),
        ("Без доступа", "/users blocked"),
    ]);
    reply
}

async fn manage(
    api: &ApiState,
    members: &mut Members,
    owner: i64,
    args: &str,
    selected: Option<&str>,
) -> Vec<(i64, Reply)> {
    let mut words = args.split_whitespace();
    let action = words.next().unwrap_or("pending");
    let arg = words.next().unwrap_or_default();
    if matches!(action, "pending" | "approved" | "blocked") {
        return vec![(owner, list(members, action, arg))];
    }
    let Some((&id, member)) = members.iter_mut().find(|(_, m)| m.ticket == arg) else {
        return vec![(owner, Reply::new("Эта кнопка устарела. Откройте /users."))];
    };
    if action == "view" {
        return vec![(owner, review(id, member))];
    }
    if matches!(
        action,
        "allow" | "edit" | "page" | "feature" | "st" | "all" | "term" | "save" | "cancel"
    ) {
        let arg = words.next().unwrap_or("");
        let page = words.next().unwrap_or("");
        return editor::edit(api, owner, id, member, action, arg, page, selected).await;
    }
    let notice = match (action, member.effective_role()) {
        ("block", Role::Pending) => "Владелец отклонил заявку.",
        ("revoke", Role::Approved) => "Владелец отозвал доступ к колонке.",
        _ => return vec![(owner, Reply::new("Действие недоступно. Откройте /users."))],
    };
    member.role = Role::Blocked;
    member.grants = None;
    member.draft = None;
    member.ticket = ticket();
    member.selected = None;
    let mut answer = Reply::new(format!("{} · {id}\nДоступ закрыт", member.name));
    answer.row(&[("Управление доступом", "/users")]);
    vec![(owner, answer), (id, Reply::new(notice))]
}

pub(super) fn grants(settings: &Settings, chat: i64) -> Option<Grants> {
    if settings.chat == Some(chat) {
        return Some(Grants::full());
    }
    let member = settings.members.get(&chat)?;
    (settings.chat.is_some() && member.effective_role() == Role::Approved)
        .then(|| member.grants.clone().unwrap_or_else(Grants::full))
}

pub(super) async fn admit(
    settings: &mut Settings,
    api: &ApiState,
    chat: i64,
    name: String,
    command: &str,
    callback: bool,
) -> Admission {
    let Some(owner) = settings.chat else {
        return Admission::Replies(vec![]);
    };
    let (cmd, args) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    if chat == owner {
        return if cmd == "/users" {
            let mut replies = manage(
                api,
                &mut settings.members,
                owner,
                args,
                settings.selected.as_deref(),
            )
            .await;
            if args.is_empty() {
                if let (Some(username), Some((_, menu))) = (&settings.username, replies.first_mut())
                {
                    menu.text.push_str(&format!(
                        "\nДля приглашения отправьте ссылку на бота: https://t.me/{username}"
                    ));
                }
            }
            Admission::Replies(replies)
        } else {
            Admission::Command
        };
    }
    let role = settings.members.get(&chat).map(Member::effective_role);
    match role {
        Some(Role::Expired) if callback || cmd != "/start" => Admission::Replies(vec![(
            chat,
            Reply::new("Срок доступа истёк. Отправьте /start, чтобы попросить доступ снова."),
        )]),
        Some(Role::Approved) if cmd == "/users" => Admission::Replies(vec![(
            chat,
            Reply::new("Управлять доступом может владелец бота."),
        )]),
        Some(Role::Approved) => Admission::Command,
        Some(Role::Pending) if !callback && cmd == "/start" => Admission::Replies(vec![(
            chat,
            Reply::new("Ваша заявка ожидает решения владельца."),
        )]),
        Some(Role::Blocked) if !callback && cmd == "/start" => Admission::Replies(vec![(
            chat,
            Reply::new("Доступ к этому боту закрыт владельцем."),
        )]),
        Some(Role::Pending | Role::Blocked) => Admission::Replies(vec![]),
        None if callback => Admission::Replies(vec![]),
        None | Some(Role::Expired) => {
            // Bound the number of unanswered requests without evicting existing grants or denials.
            if settings
                .members
                .values()
                .filter(|m| m.role == Role::Pending)
                .count()
                >= 50
            {
                return Admission::Replies(vec![(
                    chat,
                    Reply::new("У владельца много открытых заявок. Попробуйте позже."),
                )]);
            }
            if role == Some(Role::Expired) {
                settings.panels.remove(&chat);
                settings.intercom.remove(&chat);
            }
            let member = Member {
                name,
                role: Role::Pending,
                ticket: ticket(),
                selected: None,
                grants: None,
                draft: None,
                term: expiry::Term::default(),
            };
            let invitation = review(chat, &member);
            settings.members.insert(chat, member);
            Admission::Replies(vec![
                (owner, invitation),
                (
                    chat,
                    Reply::new("Заявка на доступ отправлена владельцу. Ответ придёт сюда."),
                ),
            ])
        }
    }
}
