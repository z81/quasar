use crate::{
    api,
    controls::Select,
    home_assistant::model::{Entity, Snapshot},
    icons::Icon,
    state::ControlState,
};
use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Clone, Deserialize, PartialEq)]
pub(super) struct Rule {
    id: String,
    name: String,
    entity_id: String,
    source: String,
    target_label: String,
    minutes: u16,
    enabled: bool,
    action_label: Option<String>,
}

#[component]
pub(super) fn HomeRules(
    state: ControlState,
    rules: Vec<Rule>,
    disabled: bool,
    submit: EventHandler<Value>,
) -> Element {
    let mut adding = use_signal(|| false);
    // Close the form only after the server acknowledges creation.
    let count = rules.len();
    let mut last = use_signal(|| count);
    use_effect(use_reactive((&count,), move |(count,)| {
        if count > *last.peek() {
            adding.set(false);
        }
        last.set(count);
    }));
    rsx! {
        h3 { "Уведомления умного дома" }
        for rule in rules {
            div { class:"form-field", key:"{rule.id}",
                label { class:"toggle-field", title:format!("{} · {}",rule.source,rule.entity_id),
                    span { "{rule.name} · {rule.target_label} · {rule.minutes} мин" }
                    input { r#type:"checkbox", checked:rule.enabled, disabled,
                        onclick: { let id=rule.id.clone();move |e| {
                            e.prevent_default();
                            submit.call(json!({"action":"enable_home_rule","rule_id":id,"enabled":!rule.enabled}));
                        } } }
                }
                if let Some(label) = &rule.action_label { small { "Кнопка в сообщении: {label}" } }
                button { class:"text-button", r#type:"button", disabled,
                    aria_label:format!("Удалить правило для {}",rule.name),
                    onclick:move |_|submit.call(json!({"action":"remove_home_rule","rule_id":rule.id})), "Удалить" }
            }
        }
        if adding() {
            Composer { state, disabled, submit, cancel:move |_|adding.set(false) }
        } else {
            button { class:"qc-button", r#type:"button", disabled, onclick:move |_|adding.set(true),
                Icon { name:"plus", size:16 } "Добавить правило" }
        }
    }
}

struct Item<'a> {
    key: String,
    label: String,
    source: &'a str,
    entity: &'a Entity,
}

#[component]
fn Composer(
    state: ControlState,
    disabled: bool,
    submit: EventHandler<Value>,
    cancel: EventHandler<()>,
) -> Element {
    let mut catalog = use_resource(move || api::get::<Vec<Snapshot>>(state, "/home-assistant"));
    let mut watched = use_signal(String::new);
    let mut target = use_signal(String::new);
    let mut minutes = use_signal(|| "5".to_owned());
    let mut controlled = use_signal(String::new);
    let mut control_id = use_signal(String::new);
    let mut raw = use_signal(String::new);
    let data = catalog.read();
    let sources = data
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut items = vec![];
    for source in sources
        .iter()
        .filter(|s| !s.stale && s.grouping == "registry")
    {
        for device in &source.devices {
            for entity in &device.entities {
                let mut label = entity.name.clone();
                if let Some(area) = &device.area {
                    label.push_str(&format!(" · {area}"));
                }
                if sources.len() > 1 {
                    label.push_str(&format!(" · {}", source.source));
                }
                items.push(Item {
                    key: json!([source.source, entity.id]).to_string(),
                    label,
                    source: &source.source,
                    entity,
                });
            }
        }
    }
    items.sort_by(|a, b| (&a.label, &a.key).cmp(&(&b.label, &b.key)));
    for group in items.chunk_by_mut(|a, b| a.label == b.label) {
        if group.len() > 1 {
            for item in group {
                item.label.push_str(&format!(" ({})", item.entity.id));
            }
        }
    }
    let watched_key = watched();
    let subject = items.iter().find(|item| item.key == watched_key);
    let (fixed, states) = subject
        .map(|item| item.entity.target_states())
        .unwrap_or_default();
    let (selected, operation) = (controlled(), control_id());
    let device = items.iter().find(|item| item.key == selected);
    let control = device.and_then(|item| item.entity.controls.iter().find(|c| c.id == operation));
    let action = device.zip(control).and_then(|(item, c)| {
        let value = match c.kind.as_str() {
            "toggle" => json!(raw().parse::<bool>().ok()?),
            "select" => json!(c.options.iter().find(|choice| choice.value == raw())?.value),
            "range" => json!(raw()
                .replace(',', ".")
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())?),
            _ => return None,
        };
        Some(json!({"source":item.source,"entity_id":item.entity.id,"control":c.id,"value":value}))
    });
    let target_value = target();
    let delay = minutes()
        .parse::<u16>()
        .ok()
        .filter(|m| (1..=1440).contains(m));
    let valid_target = !target_value.trim().is_empty()
        && !matches!(target_value.trim(), "unknown" | "unavailable")
        && (!fixed || states.contains_key(target_value.as_str()));
    let ready = !disabled
        && valid_target
        && delay.is_some()
        && subject.is_some()
        && (selected.is_empty() || action.is_some());
    let payload=subject.map(|item|json!({"action":"add_home_rule","rule":{
        "source":item.source,"entity_id":item.entity.id,"target":target_value.trim(),
        "target_label":item.entity.state_label(target_value.trim()),"minutes":delay,"action":action
    }}));
    rsx! {
        form { class:"telegram-token-form", onsubmit:move |e|{e.prevent_default();if ready {if let Some(p)=&payload {submit.call(p.clone());}}},
            if items.is_empty() {
                if catalog.pending() {p { class:"form-help",role:"status","Загружаем устройства…" }}
                else {
                    p { class:"form-help", "В реестре Home Assistant нет доступных устройств. Проверьте подключение и доступ к Assist." }
                    button { class:"qc-button",r#type:"button",onclick:move |_|catalog.restart(),"Обновить устройства" }
                }
            } else {
                Select { label:"Наблюдать за устройством", value:watched_key,
                    options:items.iter().map(|i|(i.key.clone(),i.label.clone())).collect(), disabled,
                    onchange:move |v|{watched.set(v);target.set(String::new());} }
                if let Some(item)=subject {
                    if fixed {
                        Select { label:"При состоянии", value:target_value, disabled,
                            options:states.iter().map(|(v,l)|(v.to_string(),l.to_string())).collect(),
                            onchange:move |v|target.set(v) }
                    } else {
                        label { class:"form-field", span {"При состоянии"}
                            input { class:"qc-input",value:target,list:"home-notice-states", maxlength:"255", required:true, disabled,
                                oninput:move |e|target.set(e.value()) }
                        }
                        datalist { id:"home-notice-states", for (value,label) in states {option { value,label }} }
                    }
                    p {class:"form-help","Сейчас: " {item.entity.state_label(&item.entity.state)} }
                }
                label { class:"form-field", span {"Сколько минут должно длиться состояние"}
                    input { class:"qc-input",r#type:"number",min:1,max:1440,step:1,value:minutes,required:true, disabled,
                        oninput:move |e|minutes.set(e.value()) }
                }
                Select { label:"Действие в уведомлении", value:selected.clone(), disabled,
                    options:std::iter::once((String::new(),"Без действия".into())).chain(items.iter()
                        .filter(|i|i.entity.category.as_deref()!=Some("config") && !i.entity.controls.is_empty() && !i.entity.unavailable())
                        .map(|i|(i.key.clone(),i.label.clone()))).collect(),
                    onchange:move |v|{controlled.set(v);control_id.set(String::new());raw.set(String::new());} }
                if let Some(item)=device {
                    Select { label:"Параметр устройства",value:operation,disabled,
                        options:item.entity.controls.iter().map(|c|(c.id.clone(),c.label.clone())).collect(),
                        onchange:move |v|{control_id.set(v);raw.set(String::new());} }
                }
                if let Some(c)=control {
                    if c.kind == "range" {
                        label { class:"form-field",span {"Значение кнопки"}
                            input { class:"qc-input",r#type:"number",min:c.min.map(|n|n.to_string()),max:c.max.map(|n|n.to_string()),step:"any",
                                value:raw,required:true,disabled,oninput:move |e|raw.set(e.value()) }
                            small { {format!("От {} до {} {} · шаг {}",c.min.unwrap_or_default(),c.max.unwrap_or_default(),c.unit.as_deref().unwrap_or(""),c.step.unwrap_or(1.0))} }
                        }
                    } else {
                        Select { label:"Значение кнопки",value:raw(), disabled,
                            options:if c.kind=="toggle" {vec![("true".into(),"Включить".into()),("false".into(),"Выключить".into())]}
                            else {c.options.iter().map(|choice|(choice.value.clone(),choice.label.clone())).collect()},
                            onchange:move |v|raw.set(v) }
                    }
                }
            }
            div { class:"gm-actions",
                button { class:"qc-button qc-primary",r#type:"submit",disabled:!ready,"Сохранить правило" }
                button { class:"qc-button",r#type:"button",disabled,onclick:move |_|cancel.call(()),"Отмена" }
            }
        }
    }
}
