use std::collections::BTreeSet;

use crate::{
    api::ApiState,
    stations::StationSummary,
    telegram::commands::{station_key, Reply},
};

use super::{grants::Feature, review, ticket, Grants, Member, Role};

const PAGE: usize = 5;

fn page(
    grants: &Grants,
    stations: &[StationSummary],
    requested: usize,
    id: i64,
    member: &Member,
) -> Reply {
    let p = requested.min(stations.len().saturating_sub(1) / PAGE);
    let key = &member.ticket;
    let mut r = Reply::new(format!("Доступ для {} · {id}\nВыберите разделы и колонки. Умный дом открывает устройства общего дома.", member.name));
    for pair in Feature::ALL.chunks(2) {
        r.keyboard.push(
            pair.iter()
                .map(|(feature, slug, name)| {
                    (
                        format!("{} {name}", mark(grants.features.contains(feature))),
                        format!("/users feature {key} {slug} {p}"),
                    )
                })
                .collect(),
        );
    }
    r.keyboard.push(vec![(
        format!(
            "{} Все колонки, включая новые",
            mark(grants.stations.is_none())
        ),
        format!("/users all {key} {p}"),
    )]);
    for station in stations.iter().skip(p * PAGE).take(PAGE) {
        r.keyboard.push(vec![(
            format!(
                "{} {}",
                mark(grants.station(&station.duid)),
                station.name.chars().take(56).collect::<String>()
            ),
            format!("/users st {key} {} {p}", station_key(station)),
        )]);
    }
    if stations.len() > PAGE {
        let mut nav = Vec::new();
        if p > 0 {
            nav.push(("← Колонки".into(), format!("/users page {key} {}", p - 1)));
        }
        if (p + 1) * PAGE < stations.len() {
            nav.push(("Колонки →".into(), format!("/users page {key} {}", p + 1)));
        }
        r.keyboard.push(nav);
    }
    if stations.is_empty() {
        r.text.push_str("\nКолонки пока не зарегистрированы.");
    }
    if !grants.features.is_empty() && grants.stations.as_ref().is_none_or(|ids| !ids.is_empty()) {
        let label = if member.role == Role::Approved {
            "Сохранить права"
        } else {
            "Одобрить доступ"
        };
        r.row(&[(label, &format!("/users save {key}"))]);
    }
    r.row(&[("Отмена", &format!("/users cancel {key}"))]);
    r
}

fn mark(selected: bool) -> &'static str {
    if selected {
        "✓"
    } else {
        "▫"
    }
}

pub(super) async fn edit(
    api: &ApiState,
    owner: i64,
    id: i64,
    member: &mut Member,
    action: &str,
    arg: &str,
    page_arg: &str,
) -> Vec<(i64, Reply)> {
    if action == "cancel" {
        member.draft = None;
        member.ticket = ticket();
        return vec![(owner, review(id, member))];
    }
    let mut stations = match api.storage.list().await {
        Ok(list) => list,
        Err(_) => {
            return vec![(
                owner,
                Reply::new("Не удалось загрузить колонки. Откройте /users ещё раз."),
            )]
        }
    };
    stations.retain(|s| !s.duid.is_empty() && s.duid != "all");
    stations.sort_by(|a, b| a.name.cmp(&b.name).then(a.duid.cmp(&b.duid)));
    let opening = matches!(
        (action, member.role),
        ("allow", Role::Pending | Role::Blocked) | ("edit", Role::Approved)
    );
    if opening {
        let mut draft = if member.role == Role::Approved {
            member.grants.clone().unwrap_or_else(Grants::full)
        } else {
            Grants::guest()
        };
        if member.role != Role::Approved && stations.len() == 1 {
            draft.stations = Some(BTreeSet::from([stations[0].duid.clone()]));
        }
        member.draft = Some(draft);
    }
    let Some(draft) = &mut member.draft else {
        return vec![(owner, Reply::new("Эта кнопка устарела. Откройте /users."))];
    };
    let mut requested = page_arg.parse::<usize>().unwrap_or(0);
    if let Some(ids) = &mut draft.stations {
        ids.retain(|id| stations.iter().any(|s| s.duid == *id));
    }
    match action {
        "allow" | "edit" if opening => {}
        "page" => requested = arg.parse().unwrap_or(0),
        "feature" => {
            let Some((feature, _, _)) = Feature::ALL.iter().find(|(_, slug, _)| *slug == arg)
            else {
                return vec![(owner, Reply::new("Раздел не найден. Откройте /users."))];
            };
            if !draft.features.remove(feature) {
                draft.features.insert(*feature);
            }
        }
        "all" => {
            draft.stations = if draft.stations.is_some() {
                None
            } else {
                Some(BTreeSet::new())
            };
            requested = arg.parse().unwrap_or(0);
        }
        "st" => {
            let Some(s) = stations.iter().find(|s| station_key(s) == arg) else {
                return vec![(
                    owner,
                    Reply::new("Колонка уже недоступна. Откройте /users."),
                )];
            };
            let ids = draft
                .stations
                .get_or_insert_with(|| stations.iter().map(|s| s.duid.clone()).collect());
            if !ids.remove(&s.duid) {
                ids.insert(s.duid.clone());
            }
        }
        "save" => {
            if draft.features.is_empty() || draft.stations.as_ref().is_some_and(BTreeSet::is_empty)
            {
                return vec![(
                    owner,
                    Reply::new("Выберите хотя бы один раздел и одну колонку."),
                )];
            }
            let room_names = if draft.stations.is_none() {
                "все, включая новые".to_string()
            } else {
                stations
                    .iter()
                    .filter(|s| draft.station(&s.duid))
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let features = Feature::ALL
                .iter()
                .filter(|(f, _, _)| draft.features.contains(f))
                .map(|(_, _, n)| *n)
                .collect::<Vec<_>>()
                .join(", ");
            let summary = format!("Колонки · {room_names}\nРазделы · {features}");
            let was_approved = member.role == Role::Approved;
            if member
                .selected
                .as_deref()
                .is_some_and(|id| !draft.station(id))
            {
                member.selected = None;
            }
            member.grants = member.draft.take();
            member.role = Role::Approved;
            member.ticket = ticket();
            let mut confirmation = Reply::new(format!(
                "{} · {id}\nПрава сохранены.\n{summary}",
                member.name
            ));
            confirmation.row(&[("Управление доступом", "/users")]);
            let message = if was_approved {
                "Владелец обновил ваш доступ."
            } else {
                "Доступ одобрен."
            };
            return vec![
                (owner, confirmation),
                (
                    id,
                    Reply::new(format!("{message}\n{summary}\nОткройте /menu.")),
                ),
            ];
        }
        _ => return vec![(owner, Reply::new("Действие недоступно. Откройте /users."))],
    }
    // Each editing keyboard applies to its exact draft. An older tap cannot undo a saved change.
    member.ticket = ticket();
    vec![(
        owner,
        page(
            member.draft.as_ref().expect("draft opened"),
            &stations,
            requested,
            id,
            member,
        ),
    )]
}
