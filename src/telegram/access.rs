//! Admission to private chats. The owner is established by the web panel's one-time link.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{commands::Reply, Settings};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    Pending,
    Approved,
    Blocked,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Member {
    name: String,
    role: Role,
    ticket: String,
    pub selected: Option<String>,
}

type Members = BTreeMap<i64, Member>;

pub(super) enum Admission {
    Command,
    Replies(Vec<(i64, Reply)>),
}

fn ticket() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn review(id: i64, member: &Member) -> Reply {
    let mut reply = Reply::new(format!("{}\nTelegram ID {}", member.name, id));
    let actions: &[(&str, &str)] = match member.role {
        Role::Pending => {
            reply.text.insert_str(0, "Заявка на доступ к Quasar\n");
            &[("Одобрить", "allow"), ("Отклонить", "block")]
        }
        Role::Approved => &[("Отозвать доступ", "revoke")],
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
    let mut group = members.iter().filter(|(_, m)| m.role == role).peekable();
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

fn manage(members: &mut Members, owner: i64, args: &str) -> Vec<(i64, Reply)> {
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
    let (role, notice) = match (action, member.role) {
        ("allow", Role::Pending | Role::Blocked) => (
            Role::Approved,
            "Доступ одобрен. Откройте /menu для управления колонкой.",
        ),
        ("block", Role::Pending) => (Role::Blocked, "Владелец отклонил заявку."),
        ("revoke", Role::Approved) => (Role::Blocked, "Владелец отозвал доступ к колонке."),
        _ => return vec![(owner, Reply::new("Действие недоступно. Откройте /users."))],
    };
    member.role = role;
    member.ticket = ticket();
    member.selected = None;
    let mut answer = Reply::new(format!(
        "{} · {}\n{}",
        member.name,
        id,
        if role == Role::Approved {
            "Доступ открыт"
        } else {
            "Доступ закрыт"
        }
    ));
    answer.row(&[("Управление доступом", "/users")]);
    vec![(owner, answer), (id, Reply::new(notice))]
}

pub(super) fn admit(
    settings: &mut Settings,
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
            let mut replies = manage(&mut settings.members, owner, args);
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
    match settings.members.get(&chat).map(|m| m.role) {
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
        Some(_) => Admission::Replies(vec![]),
        None if callback => Admission::Replies(vec![]),
        None => {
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
            let member = Member {
                name,
                role: Role::Pending,
                ticket: ticket(),
                selected: None,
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
