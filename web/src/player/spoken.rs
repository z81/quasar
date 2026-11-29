use dioxus::prelude::*;
use gloo_net::http::Request;
use gloo_timers::future::TimeoutFuture;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{api, controls::Select, icons::Icon, state::ControlState};

#[derive(Clone, PartialEq, Deserialize)]
struct Chapter {
    title: String,
    start: f64,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Item {
    id: String,
    kind: String,
    title: String,
    series: String,
    duration: f64,
    chapters: Vec<Chapter>,
    position: f64,
    downloading: bool,
    error: Option<String>,
}

#[derive(Clone, PartialEq, Deserialize)]
struct Active {
    id: String,
    state: String,
    position: f64,
    sleep_at: Option<f64>,
    error: Option<String>,
}

#[derive(Default, Clone, PartialEq, Deserialize)]
struct Library {
    items: Vec<Item>,
    active: Option<Active>,
}

fn timestamp(value: f64) -> String {
    let s = value as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[component]
pub fn Books(state: ControlState, duid: String) -> Element {
    let mut library = use_signal(|| None::<Library>);
    let mut load_error = use_signal(|| None::<String>);
    let mut error = use_signal(|| None::<String>);
    let mut busy = use_signal(|| false);
    let mut version = use_signal(|| 0u64);
    let mut selected = use_signal(String::new);
    let mut feed = use_signal(String::new);
    let mut confirm = use_signal(String::new);
    let endpoint = format!("/devices/{}/spoken", api::encoded(&duid));
    let poll = endpoint.clone();
    use_future(move || {
        let url = poll.clone();
        async move {
            loop {
                if !*busy.peek() {
                    let revision = *version.peek();
                    let result = api::get::<Library>(state, &url).await;
                    if !*busy.peek() && revision == *version.peek() {
                        match result {
                            Ok(data) => {
                                library.set(Some(data));
                                load_error.set(None);
                            }
                            Err(reason) => load_error.set(Some(reason)),
                        }
                    }
                }
                TimeoutFuture::new(3000).await;
            }
        }
    });
    let finish = use_callback(move |result: Result<Library, String>| {
        match result {
            Ok(data) => {
                library.set(Some(data));
                load_error.set(None);
            }
            Err(reason) => error.set(Some(reason)),
        }
        busy.set(false);
    });
    let command = use_callback(move |body: Value| {
        if *busy.peek() {
            return;
        }
        let url = endpoint.clone();
        busy.set(true);
        version += 1;
        error.set(None);
        confirm.set(String::new());
        spawn(async move {
            let result = async {
                api::mutate(state, "POST", &url, Some(&body))
                    .await?
                    .json::<Library>()
                    .await
                    .map_err(|_| "Не удалось прочитать библиотеку".to_owned())
            }
            .await;
            finish.call(result);
        });
    });
    let data = library().unwrap_or_default();
    let chosen = selected();
    let item = data
        .items
        .iter()
        .find(|i| i.id == chosen)
        .or_else(|| {
            data.active
                .as_ref()
                .and_then(|a| data.items.iter().find(|i| i.id == a.id))
        })
        .or_else(|| data.items.first());
    let disabled = busy();
    rsx! {
        section { class:"card settings-card", aria_label:"Книги и подкасты",
            if let Some(reason) = error().or(load_error()) { p { class:"form-feedback failure", role:"alert", "{reason}" } }
            if let Some(item) = item {
                {
                    let id = item.id.clone();
                    let remove = id.clone();
                    let active = data.active.as_ref().filter(|a| a.id == id);
                    let pos = active.map_or(item.position, |a| a.position);
                    let chapter = item.chapters.iter().rposition(|c|c.start <= pos).unwrap_or(0);
                    let playing = active.is_some_and(|a| matches!(a.state.as_str(),"playing"|"buffering"));
                    let transport_icon = if playing { "pause" } else { "play" };
                    let label = if item.kind=="book" {"Аудиокнига"} else {"Подкаст"};
                    rsx! {
                        Select { label:"Запись в библиотеке", value:id.clone(), disabled,
                            options:data.items.iter().map(|i|(i.id.clone(), if i.series.is_empty(){i.title.clone()}else{format!("{} · {}",i.series,i.title)})).collect::<Vec<_>>(),
                            onchange:move |v:String| { selected.set(v); confirm.set(String::new()); } }
                        div { class:"gm-now-meta", p {class:"gm-source","{label}"} h2 {"{item.title}"}
                            if !item.series.is_empty(){p{"{item.series}"}}
                        }
                        if item.duration > 0.0 {
                            div { class:"gm-next", "{timestamp(pos)} / {timestamp(item.duration)}" }
                            if let Some(reason) = active.and_then(|a|a.error.as_ref()) { p {class:"form-feedback failure","{reason}"} }
                            div { class:"gm-actions",
                                button { class:"qc-button qc-primary", disabled:disabled||!state.can_send(), onclick:{let key=id.clone(); move |_| command.call(json!({
                                    "action":if playing {"pause_spoken_audio"} else {"resume_spoken_audio"}, "item":key
                                }))}, Icon { name:transport_icon, size:16 }
                                    if playing {"Пауза"}else if pos>0.0 && pos<item.duration {"Продолжить"}else{"Слушать"} }
                                if active.is_some() {
                                    for (n,label) in [(-30,"−30 с"),(30,"+30 с")] {
                                        button { class:"qc-button", disabled, onclick:{let key=id.clone();move |_|command.call(json!({"action":"seek_spoken_audio","seconds":n,"item":key}))}, "{label}" }
                                    }
                                }
                            }
                            if active.is_some() && item.chapters.len()>1 {
                                Select { label:"Глава", value:chapter.to_string(), disabled,
                                    options:item.chapters.iter().enumerate().map(|(i,c)|(i.to_string(),format!("{} · {}",timestamp(c.start),c.title))).collect::<Vec<_>>(),
                                    onchange:{let key=id.clone();move|v:String|{if let Ok(i)=v.parse::<usize>(){command.call(json!({"action":"seek_spoken_audio","chapter":i+1,"item":key}));}}} }
                            }
                            if let Some(active) = active {
                                label {class:"toggle-field",
                                    input {r#type:"checkbox",checked:active.sleep_at.is_some(),disabled,
                                        onchange:{let key=id.clone();move |e:FormEvent|command.call(json!({"action":"sleep_after_chapter","enabled":e.checked(),"item":key}))}}
                                    span { if item.chapters.len()>1 {"Остановить в конце главы"}else{"Остановить в конце записи"} }
                                }
                            }
                        } else {
                            button {class:"qc-button qc-primary",disabled:disabled||item.downloading,
                                onclick:{let id=id.clone();move |_|command.call(json!({"action":"download_episode","item":id}))},
                                if item.downloading {"Загрузка…"}else{"Скачать выпуск"} }
                        }
                        if let Some(reason) = &item.error {p{class:"form-feedback failure","{reason}"}}
                        if confirm()==id {
                            div { class:"gm-actions", button {class:"qc-button", disabled,onclick:move |_|command.call(json!({"action":"remove_item","item":remove})), "Удалить из библиотеки"}
                                button {class:"qc-button qc-quiet",onclick:move |_|confirm.set(String::new()),"Отмена"} }
                        }else{
                            button {class:"text-button", disabled:disabled||item.downloading,onclick:move |_|confirm.set(id.clone()), "Удалить запись"}
                        }
                    }
                }
            }
            details {class:"gm-dashboard", open: data.items.is_empty(),
                summary {class:"qc-button",Icon{name:"plus",size:16}"Добавить в библиотеку"}
                div {class:"gm-form",
                    label {r#for:"spoken-file","Аудиофайл"}
                    input {id:"spoken-file",class:"qc-input",r#type:"file",accept:".m4b,.m4a,.mp3,.ogg,.opus,.flac,.wav,.mka,audio/*",disabled,
                        onchange:move|event|{
                            let Some(file)=event.files().into_iter().next()else{return};
                            if file.size()>512*1024*1024{error.set(Some("Аудиофайл больше 512 МиБ".into()));return;}
                            let Some(blob)=file.inner().downcast_ref::<web_sys::File>().cloned()else{error.set(Some("Не удалось открыть файл".into()));return;};
                            let name=file.name();
                            let title=name.rsplit_once('.').map_or(name.as_str(),|(stem,_)|stem);
                            let url=format!("/devices/{}/spoken-upload?title={}",api::encoded(&duid),api::encoded(title));
                            busy.set(true);version+=1;error.set(None);
                            spawn(async move{
                                let result=async{
                                    let req=Request::post(&url).header("Content-Type","application/octet-stream").body(blob).map_err(|_|"Не удалось открыть файл".to_owned())?;
                                    let res=req.send().await.map_err(|_|"Загрузка прервалась".to_owned())?;
                                    api::checked(state,res).await?.json::<Library>().await.map_err(|_|"Не удалось прочитать библиотеку".to_owned())
                                }.await;
                                finish.call(result);
                            });
                        } }
                    label {r#for:"spoken-feed","RSS подкаста"}
                    input {id:"spoken-feed",class:"qc-input",r#type:"url",placeholder:"https://…",value:feed(),oninput:move|e|feed.set(e.value())}
                    button {class:"qc-button", disabled:disabled||!feed().trim().starts_with("https://"),
                        onclick:move |_|command.call(json!({"action":"import_feed","url":feed().trim()})), "Добавить или обновить выпуски"}
                    if disabled {p{class:"field-help",role:"status","Обрабатываем запрос…"}}
                }
            }
        }
    }
}
