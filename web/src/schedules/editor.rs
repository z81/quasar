use dioxus::prelude::*;
use serde_json::json;

use super::Rule;
use super::{
    music::{PreviewButton, SoundPicker, WakeVolume},
    mutate, time, AlarmVolume, PanelData, Schedule, ScheduleMusic, WEEKDAYS,
};
use crate::icons::Icon;
use crate::state::ControlState;
use crate::{api, controls::Select};

#[derive(Clone, PartialEq)]
struct Draft {
    kind: String,
    title: String,
    text: String,
    music: Option<ScheduleMusic>,
    volume: Option<AlarmVolume>,
    time: String,
    date: String,
    weekdays: Vec<u8>,
    timezone: String,
    mode: String,
    work_days: String,
    rest_days: String,
    before_minutes: String,
    calendar: (String, String),
    enabled: bool,
}

impl Draft {
    fn new(item: Option<&Schedule>, timezone: &str, now: &str) -> Self {
        if let Some(item) = item {
            return Self {
                kind: item.kind.clone(),
                title: item.title.clone(),
                text: item.text.clone(),
                music: item.music.clone(),
                volume: item.volume,
                time: if item.time.is_empty() {
                    "07:00".into()
                } else {
                    item.time.clone()
                },
                date: match &item.rule {
                    Some(Rule::Shifts { start, .. }) => start.clone(),
                    _ => item
                        .date
                        .clone()
                        .unwrap_or_else(|| time::tomorrow(now, &item.timezone)),
                },
                weekdays: if item.weekdays.is_empty() {
                    vec![1, 2, 3, 4, 5]
                } else {
                    item.weekdays.clone()
                },
                timezone: item.timezone.clone(),
                mode: match &item.rule {
                    Some(Rule::Shifts { .. }) => "shifts",
                    Some(Rule::Meetings { .. }) => "meetings",
                    None if item.weekdays.is_empty() => "once",
                    None => "weekly",
                }
                .into(),
                work_days: match &item.rule {
                    Some(Rule::Shifts { work_days, .. }) => work_days.to_string(),
                    _ => "2".into(),
                },
                rest_days: match &item.rule {
                    Some(Rule::Shifts { rest_days, .. }) => rest_days.to_string(),
                    _ => "2".into(),
                },
                before_minutes: match &item.rule {
                    Some(Rule::Meetings { before_minutes, .. }) => before_minutes.to_string(),
                    _ => "30".into(),
                },
                calendar: match &item.rule {
                    Some(Rule::Meetings {
                        source, entity_id, ..
                    }) => (source.clone(), entity_id.clone()),
                    _ => Default::default(),
                },
                enabled: item.enabled,
            };
        }
        let timezone = if timezone.is_empty() {
            time::browser_timezone()
        } else {
            timezone.to_string()
        };
        Self {
            kind: "alarm".to_string(),
            title: String::new(),
            text: String::new(),
            music: None,
            volume: None,
            time: "07:00".to_string(),
            date: time::tomorrow(now, &timezone),
            weekdays: vec![1, 2, 3, 4, 5],
            timezone,
            mode: "once".into(),
            work_days: "2".into(),
            rest_days: "2".into(),
            before_minutes: "30".into(),
            calendar: Default::default(),
            enabled: true,
        }
    }

    fn recurrence_valid(&self) -> bool {
        match self.mode.as_str() {
            "weekly" => !self.weekdays.is_empty(),
            "shifts" => {
                !self.date.is_empty()
                    && [&self.work_days, &self.rest_days]
                        .into_iter()
                        .all(|v| v.parse::<u8>().is_ok_and(|n| (1..=31).contains(&n)))
            }
            "meetings" => {
                !self.calendar.0.is_empty()
                    && !self.calendar.1.is_empty()
                    && self.before_minutes.parse::<u16>().is_ok_and(|n| n <= 1440)
            }
            _ => !self.date.is_empty(),
        }
    }

    fn body(&self) -> serde_json::Value {
        let rule = match self.mode.as_str() {
            "shifts" => Some(
                json!({"kind":"shifts","start":self.date,"work_days":self.work_days.parse::<u8>().ok(),"rest_days":self.rest_days.parse::<u8>().ok()}),
            ),
            "meetings" => Some(
                json!({"kind":"meetings","source":self.calendar.0,"entity_id":self.calendar.1,"before_minutes":self.before_minutes.parse::<u16>().ok()}),
            ),
            _ => None,
        };
        json!({"kind":self.kind,"title":self.title.trim(),"text":self.text.trim(),"music":self.music,"volume":if self.kind=="alarm" {self.volume} else {None},"time":if self.mode=="meetings"{""}else{&self.time},"date":(self.mode=="once").then_some(&self.date),"weekdays":if self.mode=="weekly"{&self.weekdays[..]}else{&[]},"rule":rule,"timezone":self.timezone.trim(),"enabled":self.enabled})
    }

    fn valid(&self, native_alarm_supported: Option<bool>) -> bool {
        !self.title.trim().is_empty()
            && self.title.trim().chars().count() <= 120
            && !self.time.is_empty()
            && !self.timezone.trim().is_empty()
            && (self.kind != "alarm"
                || native_alarm_supported != Some(false)
                || self.music.is_some())
            && self
                .music
                .as_ref()
                .is_none_or(|music| !music.track_id.is_empty())
            && (self.kind != "alarm" || self.volume.is_none_or(|v| v.start <= v.target))
            && (self.kind != "reminder" || !self.text.trim().is_empty())
            && self.recurrence_valid()
    }
}

#[component]
pub(super) fn ScheduleEditor(
    state: ControlState,
    duid: String,
    mut data: PanelData,
    initial: Option<Schedule>,
    timezone: String,
    server_time: String,
    native_alarm_supported: Option<bool>,
) -> Element {
    let mut draft = use_signal(|| {
        let mut draft = Draft::new(initial.as_ref(), &timezone, &server_time);
        if initial.is_none() && native_alarm_supported == Some(false) {
            draft.kind = "reminder".to_string();
        }
        draft
    });
    let initial_id = initial.as_ref().map(|item| item.id.clone());
    let editing = initial.is_some();
    let value = draft();
    let busy = (data.busy)();
    let submit_duid = duid.clone();
    rsx! {
        section { class: "card settings-card schedule-editor", aria_label: "Создание или изменение расписания", onmounted: move |event| async move {
            if editing { let _ = event.scroll_to(dioxus::html::ScrollBehavior::Instant).await; }
        },
            div { class: "schedule-editor-heading",
                span { class: "card-kicker", Icon { name: "alarm", size: 16 } if editing { "ИЗМЕНИТЬ РАСПИСАНИЕ" } else { "НОВОЕ РАСПИСАНИЕ" } }
                if editing { button { class: "text-button", disabled: busy, onclick: move |_| { data.editing.set(None); let revision=*data.editor_revision.peek()+1; data.editor_revision.set(revision); }, "Отмена" } }
            }
            h2 { if editing { "Уточним планы." } else { "Всё вовремя." } }
            p { class: "settings-intro", "Выберите время — колонка подаст сигнал или произнесёт ваше напоминание." }
            form { onsubmit: move |event| {
                event.prevent_default();
                let value=draft();
                if !value.valid(native_alarm_supported) || busy { return; }
                let body=value.body();
                let (method,suffix)=initial_id.as_ref().map(|id|("PUT",format!("/{}",api::encoded(id)))).unwrap_or(("POST",String::new()));
                mutate(state,submit_duid.clone(),data,method,suffix,Some(body),true);
            },
                div { class: "schedule-kind-tabs", role: "group", aria_label: "Тип расписания",
                    for (kind,label,icon) in [("alarm","Будильник","alarm"),("reminder","Напоминание","bell")] {
                        button { r#type: "button", class: if value.kind==kind { "schedule-kind chosen" }else{"schedule-kind"}, aria_pressed: value.kind==kind, disabled: busy, onclick: move |_| { let mut d=draft.write(); d.kind=kind.into(); if kind=="reminder" && matches!(d.mode.as_str(),"shifts"|"meetings") { d.mode="once".into(); } }, Icon { name: icon, size: 16 } "{label}" }
                    }
                }
                label { class: "form-field", span { "Название" }
                    input { required: true, maxlength: "120", value: "{value.title}", placeholder: if value.kind=="alarm" {"Доброе утро"}else{"Позвонить родителям"}, disabled: busy, oninput: move |event| draft.write().title=event.value() }
                }
                if value.kind=="reminder" {
                    label { class: "form-field", span { "Что сказать" }
                        textarea { required: true, maxlength: "1000", value: "{value.text}", placeholder: "Пора выходить на встречу", disabled: busy, oninput: move |event| draft.write().text=event.value() }
                    }
                }
                div { class: "form-field",
                    SoundPicker { state, duid: duid.clone(), alarm: value.kind=="alarm", music: value.music.clone(), disabled: busy,
                        onchange: move |music| draft.write().music=music
                    }
                    if value.kind=="alarm" && native_alarm_supported==Some(false) && value.music.is_none() {
                        p { class: "form-feedback failure", role: "status", "Эта колонка не поддерживает стандартный сигнал будильника. Выберите трек." }
                    }
                }
                if value.kind == "alarm" {
                    WakeVolume { volume: value.volume, disabled: busy, onchange: move |volume| draft.write().volume=volume }
                    PreviewButton { state, duid: duid.clone(), music: value.music.clone(), volume: value.volume, disabled: busy }
                }
                div { class: "form-columns schedule-time-inputs",
                    if value.mode!="meetings" { label { class: "form-field", span { "Время" } input { r#type: "time", required: true, step: "60", value: "{value.time}", disabled: busy, oninput: move |event| draft.write().time=event.value() } }
                    }
                    Select { label: "Повтор", value: value.mode.clone(), disabled: busy, options: {
                        let mut modes = vec![("once".into(),"Один раз".into()),("weekly".into(),"По дням недели".into())];
                        if value.kind=="alarm" { modes.extend([("shifts".into(),"По сменам".into()),("meetings".into(),"Перед первой встречей".into())]); } modes
                    }, onchange: move |mode| draft.write().mode=mode }
                }
                if value.mode=="weekly" {
                    div { class: "schedule-days-field",
                        span { "Повторять в эти дни" }
                        div { class: "schedule-weekdays", role: "group", aria_label: "Дни недели",
                            for (day,label) in WEEKDAYS {
                                button { r#type: "button", class: if value.weekdays.contains(&day){"schedule-weekday chosen"}else{"schedule-weekday"}, aria_pressed: value.weekdays.contains(&day), disabled: busy,
                                    onclick: move |_| { let mut value=draft.write(); if value.weekdays.contains(&day) { value.weekdays.retain(|value| *value!=day); } else { value.weekdays.push(day); value.weekdays.sort(); } }, "{label}"
                                }
                            }
                        }
                        if value.weekdays.is_empty() { small { class: "failure", "Выберите хотя бы один день" } }
                    }
                } else if value.mode=="meetings" {
                    CalendarPicker { state, duid: duid.clone(), selected: value.calendar.clone(), disabled: busy, onchange: move |calendar| draft.write().calendar=calendar }
                    label { class: "form-field", span { "За сколько минут до встречи" } input { r#type: "number", required: true, min: "0", max: "1440", value: "{value.before_minutes}", disabled: busy, oninput: move |e| draft.write().before_minutes=e.value() } }
                } else {
                    if value.mode=="shifts" {
                        div { class: "form-columns",
                            label { class: "form-field", span { "Рабочих дней подряд" } input { r#type: "number", required: true, min: "1", max: "31", value: "{value.work_days}", disabled: busy, oninput: move |e| draft.write().work_days=e.value() } }
                            label { class: "form-field", span { "Выходных подряд" } input { r#type: "number", required: true, min: "1", max: "31", value: "{value.rest_days}", disabled: busy, oninput: move |e| draft.write().rest_days=e.value() } }
                        }
                    }
                    label { class: "form-field", span { if value.mode=="shifts" { "Первый рабочий день цикла" } else { "Дата" } } input { r#type: "date", required: true, value: "{value.date}", disabled: busy, oninput: move |event| draft.write().date=event.value() } }
                }
                label { class: "form-field", span { "Часовой пояс" }
                    input { required: true, list: "schedule-timezones", value: "{value.timezone}", placeholder: "Europe/Moscow", disabled: busy, oninput: move |event| draft.write().timezone=event.value() }
                    small { "Время выше относится к этому часовому поясу." }
                }
                datalist { id: "schedule-timezones", for zone in ["Europe/Moscow","Europe/Kaliningrad","Europe/Samara","Asia/Yekaterinburg","Asia/Novosibirsk","Asia/Krasnoyarsk","Asia/Irkutsk","Asia/Yakutsk","Asia/Vladivostok","Asia/Kamchatka","Europe/Berlin","Asia/Tbilisi","UTC"] { option { value: zone } } }
                if matches!(value.mode.as_str(), "shifts" | "meetings") {
                    OccurrencesPreview { state, duid, draft: value.clone(), disabled: busy || !value.recurrence_valid() || value.timezone.trim().is_empty() }
                }
                label { class: "toggle-field", span { strong { "Включено" } small { "Выключенное расписание сохранится без запуска." } } input { r#type: "checkbox", checked: value.enabled, disabled: busy, onchange: move |event| draft.write().enabled=event.checked() } }
                div { class: "settings-actions", button { class: "button primary", r#type: "submit", disabled: busy || !value.valid(native_alarm_supported),
                    if busy { span { class: "spinner" } "Сохраняем…" } else { Icon { name: "check", size: 16 } if editing { "Сохранить изменения" } else { "Добавить" } }
                } }
            }
        }
    }
}

#[derive(serde::Deserialize)]
struct CalendarChoice {
    source: String,
    entity_id: String,
    name: String,
}

#[component]
fn CalendarPicker(
    state: ControlState,
    duid: String,
    selected: (String, String),
    disabled: bool,
    onchange: EventHandler<(String, String)>,
) -> Element {
    let mut list = use_resource(move || {
        let url = format!("{}/calendars", super::endpoint(&duid));
        async move { api::get::<Vec<CalendarChoice>>(state, &url).await }
    });
    let response = list.read();
    let selected_id = serde_json::to_string(&selected).unwrap_or_default();
    let mut options: Vec<_> = response
        .as_ref()
        .and_then(|v| v.as_ref().ok())
        .into_iter()
        .flatten()
        .map(|c| {
            (
                serde_json::to_string(&(&c.source, &c.entity_id)).unwrap_or_default(),
                format!("{} · {}", c.name, c.source),
            )
        })
        .collect();
    if !selected.1.is_empty() && !options.iter().any(|(id, _)| *id == selected_id) {
        options.push((
            selected_id.clone(),
            format!("{} · {}", selected.1, selected.0),
        ));
    }
    rsx! {
        div { class: "form-field",
            Select { label: "Календарь Home Assistant", value: selected_id, options, disabled, onchange: move |id:String| { if let Ok(value)=serde_json::from_str(&id){onchange.call(value)} } }
            match response.as_ref() {
                None => rsx! { small {"Загружаем календари…"} },
                Some(Err(error)) => rsx! { small { class: "failure", "{error}" } button { r#type:"button", class:"text-button", onclick:move |_| list.restart(), "Повторить" } },
                Some(Ok(items)) if items.is_empty() => rsx! { small {"Нет доступных календарей. Опубликуйте нужный календарь для Assist в Home Assistant."} button { r#type:"button", class:"text-button", onclick:move |_| list.restart(), "Обновить список" } },
                _ => rsx! { small { "Учитывается первая встреча со временем начала в каждом дне." } }
            }
        }
    }
}

#[component]
fn OccurrencesPreview(state: ControlState, duid: String, draft: Draft, disabled: bool) -> Element {
    let mut busy = use_signal(|| false);
    let mut result = use_signal(|| None::<(serde_json::Value, Result<Vec<String>, String>)>);
    let input = draft.body();
    let pending = input.clone();
    let url = format!("{}/upcoming", super::endpoint(&duid));
    let cached = result.read();
    rsx! {
        div { class:"form-field",
            button { r#type:"button", class:"text-button", disabled: disabled || busy(), onclick:move |_| {
                let (url,input)=(url.clone(),pending.clone());
                busy.set(true);
                spawn(async move {
                    let times=match api::mutate(state,"POST",&url,Some(&input)).await {
                        Ok(resp)=>resp.json::<Vec<String>>().await.map_err(|_| "Не удалось прочитать расписание".into()),
                        Err(error)=>Err(error),
                    };
                    result.set(Some((input,times))); busy.set(false);
                });
            }, if busy() { "Проверяем…" } else { "Показать ближайшие звонки" } }
            if let Some((_,outcome))=cached.as_ref().filter(|(v,_)|v==&input) {
                match outcome {
                    Ok(times) if times.is_empty() => rsx! { small { "В ближайшие 16 дней звонков нет." } },
                    Ok(times) => rsx! { ul { for at in times { li { "{time::timestamp(at, &draft.timezone)}" } } } },
                    Err(err) => rsx! { small { class:"failure", "{err}" } },
                }
            }
        }
    }
}
