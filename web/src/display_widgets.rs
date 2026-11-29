use crate::{api, controls::Select, home_assistant::model::Snapshot, state::ControlState};
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
struct Config {
    timer: bool,
    sensor: Option<Sensor>,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Sensor {
    source: String,
    entity: String,
    phrase: String,
    interval_minutes: u16,
}

#[component]
pub fn DisplayWidgets(state: ControlState, duid: String) -> Element {
    let url = format!("/devices/{}/display-widgets", api::encoded(&duid));
    let init_url = url.clone();
    let initial = use_resource(move || {
        let url = init_url.clone();
        async move { api::get::<Config>(state, &url).await }
    });
    let catalog =
        use_resource(
            move || async move { api::get::<Vec<Snapshot>>(state, "/home-assistant").await },
        );
    let initial = initial.read().clone();
    let catalog = catalog.read().clone();
    rsx! {section {class:"card settings-card",
        h2 {"Виджеты дисплея"}
        match initial {
            None=>rsx!{p {role:"status","Загружаем настройки…"}},
            Some(Err(e))=>rsx!{p {class:"form-feedback failure", role:"alert","{e}"}},
            Some(Ok(config))=>rsx!{WidgetForm {state,url,config,catalog}}
        }
    }}
}

#[component]
fn WidgetForm(
    state: ControlState,
    url: String,
    config: Config,
    catalog: Option<Result<Vec<Snapshot>, String>>,
) -> Element {
    let mut draft = use_signal(|| config.clone());
    let mut saved = use_signal(|| config);
    let mut busy = use_signal(|| false);
    let mut feedback = use_signal(|| None::<Result<String, String>>);
    let mut choices = vec![(String::new(), "Без датчика".to_owned())];
    let mut sensors = Vec::new();
    for snapshot in catalog
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .into_iter()
        .flatten()
        .filter(|s| !s.stale && s.error.is_none())
    {
        for device in &snapshot.devices {
            for entity in &device.entities {
                if !matches!(entity.domain.as_str(), "sensor" | "binary_sensor")
                    && !matches!(entity.state.as_str(), "on" | "off")
                {
                    continue;
                }
                if !matches!(entity.state.as_str(), "on" | "off")
                    && !entity.state.parse::<f64>().is_ok_and(|n| n.is_finite())
                {
                    continue;
                }
                let key = format!("{}:{}", snapshot.source, entity.id);
                let label = match &device.area {
                    Some(area) => format!(
                        "{area} · {} · {} {}",
                        entity.name,
                        entity.state,
                        entity.unit.as_deref().unwrap_or("")
                    ),
                    None => format!(
                        "{} · {} {}",
                        entity.name,
                        entity.state,
                        entity.unit.as_deref().unwrap_or("")
                    ),
                };
                choices.push((key.clone(), label));
                sensors.push((
                    key,
                    snapshot.source.clone(),
                    entity.id.clone(),
                    entity.name.to_lowercase(),
                ));
            }
        }
    }
    let value = draft();
    let selected = value
        .sensor
        .as_ref()
        .map(|s| format!("{}:{}", s.source, s.entity))
        .unwrap_or_default();
    if !choices.iter().any(|(k, _)| *k == selected) {
        if let Some(s) = &value.sensor {
            choices.push((selected.clone(), format!("{} · недоступен", s.entity)));
        }
    }
    let changed = value != saved();
    let save_url = url.clone();
    rsx! {
        p {class:"field-help","В остальное время Миди показывает штатные часы. Для вывода нужен доступ к колонке по ADB."}
        label { class: "toggle-field",
            span { strong { "Обратный отсчёт таймера" } }
            input { r#type: "checkbox", checked: value.timer, disabled: busy(), onchange: move |e| {
                draft.write().timer = e.checked();
                feedback.set(None);
            } }
        }
        Select {label:"Датчик Home Assistant",value:selected,options:choices,disabled:busy(),onchange:move |key:String|{
            draft.write().sensor=sensors.iter().find(|(k,_,_,_)|k==&key).map(|(_,source,id,name)|Sensor{source:source.clone(), entity:id.clone(), phrase:name.clone(),interval_minutes:0}); feedback.set(None);
        }}
        if let Some(Err(error))=catalog {p {class:"form-feedback failure",role:"status","{error}"}}
        if let Some(sensor)=&value.sensor {
            label {class:"form-field",span{"Голосовая фраза"} input {r#type:"text",maxlength:60,placeholder:"Например, воздух",value:sensor.phrase.clone(),disabled:busy(),oninput:move |e|{if let Some(s)=&mut draft.write().sensor {s.phrase=e.value();} feedback.set(None);}}}
            Select {label:"Когда показывать датчик",value:sensor.interval_minutes.to_string(),disabled:busy(),
                options:[("0","По запросу"),("1","Каждую минуту"),("5","Каждые 5 минут"),("15","Каждые 15 минут"),("30","Каждые 30 минут"),("60","Каждый час")].into_iter().map(|(v,l)|(v.to_owned(),l.to_owned())).collect(),
                onchange:move |v:String|{if let (Ok(minutes),Some(s))=(v.parse(),&mut draft.write().sensor){s.interval_minutes=minutes;} feedback.set(None);}
            }
        }
        div {class:"gm-actions",
            button {class:"qc-button qc-primary",disabled:busy() || !changed || value.sensor.as_ref().is_some_and(|s|s.phrase.trim().is_empty()),onclick:move |_|{
                let url=save_url.clone();let config=draft();busy.set(true);feedback.set(None);
                spawn(async move{let result=api::mutate(state,"PUT",&url,Some(&serde_json::json!(config))).await;
                    match result {Ok(resp)=>match resp.json::<Config>().await {Ok(c)=>{saved.set(c.clone());draft.set(c);feedback.set(Some(Ok("Сохранено".into())));},Err(_)=>feedback.set(Some(Err("Не удалось прочитать настройки".into())))},Err(e)=>feedback.set(Some(Err(e)))} busy.set(false);
                });
            },"Сохранить"}
            if saved().sensor.is_some() {
                button {class:"qc-button",disabled:busy() || changed || !state.can_send(),onclick:move |_|{let url=url.clone();busy.set(true);feedback.set(None);
                    spawn(async move{let result=api::mutate(state,"POST",&url,None).await;feedback.set(Some(result.map(|_|"Показано на Миди".into())));busy.set(false);});
                },"Показать на Миди"}
            }
        }
        if let Some(message)=feedback(){ match message {Ok(msg)=>rsx!{p {class:"form-feedback success",role:"status","{msg}"}},Err(msg)=>rsx!{p {class:"form-feedback failure",role:"alert","{msg}"}}}}
    }
}
