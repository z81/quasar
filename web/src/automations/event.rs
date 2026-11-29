use super::{text, Data, Snapshot};
use crate::controls::Select;
use dioxus::prelude::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[component]
pub(super) fn EventFields(
    data: Data,
    index: usize,
    mut sources: Resource<Result<Vec<Snapshot>, String>>,
) -> Element {
    let mut draft = data.draft;
    let rule = &draft.read()["scenarios"][index];
    let event = &rule["event"];
    let source = text(&event["source"]);
    let entity_id = text(&event["entity_id"]);
    let catalog = sources.read();
    let snapshots = catalog
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let available: Vec<_> = snapshots
        .iter()
        .filter(|s| s.grouping == "registry" && !s.stale)
        .collect();
    let selected = available.iter().find(|s| s.source == source);
    let entities: Vec<_> = selected
        .into_iter()
        .flat_map(|s| &s.devices)
        .flat_map(|device| device.entities.iter().map(move |entity| (device, entity)))
        .collect();
    let current = entities
        .iter()
        .find(|(_, e)| e.id == entity_id)
        .map(|(_, e)| *e);
    let mut options = BTreeMap::new();
    let mut fixed_states = false;
    if let Some(entity) = current {
        let known_states: &[&str] = match entity.domain.as_str() {
            "binary_sensor" | "light" | "switch" | "input_boolean" | "fan" | "humidifier" => {
                &["off", "on"]
            }
            "cover" => &["closed", "opening", "open", "closing"],
            _ => &[],
        };
        fixed_states = !known_states.is_empty();
        for raw in known_states {
            options.insert(*raw, entity.state_label(raw));
        }
        if !entity.unavailable() {
            options
                .entry(entity.state.as_str())
                .or_insert_with(|| entity.state_label(&entity.state));
        }
        // Only the HVAC mode control represents the entity state. Presets and fan modes are attributes.
        if entity.domain == "climate" {
            if let Some(mode) = entity.controls.iter().find(|control| control.id == "mode") {
                for choice in &mode.options {
                    options.entry(&choice.value).or_insert(&choice.label);
                }
            }
        }
    }
    let mut source_options = vec![(String::new(), "Выберите источник".into())];
    if !source.is_empty() && selected.is_none() {
        source_options.push((source.clone(), format!("{source} · недоступен")));
    }
    source_options.extend(
        available
            .iter()
            .map(|snapshot| (snapshot.source.clone(), snapshot.source.clone())),
    );
    let mut entity_options = vec![(String::new(), "Выберите сущность".into())];
    if !entity_id.is_empty() && current.is_none() {
        entity_options.push((entity_id.clone(), format!("{entity_id} · недоступна")));
    }
    entity_options.extend(entities.iter().map(|(device, entity)| {
        let mut label = entity.name.clone();
        if let Some(area) = &device.area {
            label.push_str(&format!(" · {area}"));
        }
        label.push_str(&format!(" ({})", entity.id));
        (entity.id.clone(), label)
    }));
    let list_id = format!("state-options-{}", text(&rule["id"]));
    let saved = data.saved.read()["scenarios"]
        .as_array()
        .is_some_and(|rules| {
            rules.iter().any(|saved| {
                saved["id"] == rule["id"]
                    && saved["trigger"] == "home_assistant"
                    && saved["event"] == *event
                    && saved["enabled"] == true
            })
        });
    let connected = saved
        .then(|| {
            data.event_sources
                .read()
                .get(&source)
                .and_then(Value::as_bool)
        })
        .flatten();
    rsx! {
        div { class:"automation-grid",
            Select { label:"Источник Home Assistant", value:source, options:source_options,
                onchange:move |selected: String| draft.with_mut(|d| {
                    let event = &mut d["scenarios"][index]["event"];
                    if event["source"] != selected {
                        *event = json!({"source":selected,"entity_id":"","from":"","to":""});
                    }
                })
            }
            Select { label:"Сущность", value:entity_id.clone(), options:entity_options, disabled:selected.is_none(),
                onchange:move |selected: String| draft.with_mut(|d| {
                    let event = &mut d["scenarios"][index]["event"];
                    if event["entity_id"] != selected {
                        event["entity_id"]=json!(selected); event["from"]=json!(""); event["to"]=json!("");
                    }
                })
            }
            for (field,label,placeholder) in [("from","Из состояния","Любое"),("to","В состояние","Выберите состояние")] {
                if fixed_states {
                    Select { label, value:text(&event[field]), options: {
                        let mut choices=vec![(String::new(),placeholder.into())];
                        if let Some(previous) = event[field].as_str().filter(|s| !s.is_empty() && !options.contains_key(*s)) {
                            choices.push((previous.to_owned(),previous.to_owned()));
                        }
                        choices.extend(options.iter().map(|(&raw,&name)| (raw.to_owned(),name.to_owned())));
                        choices
                    }, onchange:move |raw: String| draft.with_mut(|d| d["scenarios"][index]["event"][field]=json!(raw)) }
                } else {
                    label { class:"form-field", span { "{label}" }
                        input { class:"qc-input", value:text(&event[field]), list:list_id.clone(), maxlength:"255",
                            placeholder:if field=="to" { "Введите новое значение" } else { placeholder }, disabled:entity_id.is_empty(),
                            oninput:move |e| draft.with_mut(|d| d["scenarios"][index]["event"][field]=json!(e.value())) }
                    }
                }
            }
            if !fixed_states { datalist { id:list_id, for (raw,label) in options { option { value:raw, label } } } }
        }
        if let Some(entity) = current { p { class:"field-help", "Текущее состояние: " {entity.state_label(&entity.state)}
            if !entity.unavailable() { if let Some(unit) = &entity.unit { " {unit}" } }
        } }
        if let Some(connected) = connected { p { class:"field-help", role:"status",
            if connected { "Подписка на события активна" } else { "Ожидание подключения к событиям Home Assistant" }
        } }
        if sources.pending() && available.is_empty() { p { class:"field-help", "Загрузка устройств…" } }
        else if catalog.as_ref().is_some_and(Result::is_err) || available.is_empty() {
            p { class:"field-help", "Нет доступного реестра Home Assistant. Проверьте подключение и доступ к сущностям в Assist." }
            button { class:"button secondary", onclick:move |_| sources.restart(), "Обновить источники" }
        }
    }
}
