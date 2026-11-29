use std::rc::Rc;

use dioxus::prelude::*;

use crate::icons::Icon;

/// A controlled picker. Group titles, when present, correspond to options by index.
#[component]
pub fn Select(
    label: String,
    value: String,
    options: Vec<(String, String)>,
    onchange: EventHandler<String>,
    #[props(default)] disabled: bool,
    #[props(default)] groups: Vec<String>,
    #[props(default)] hide_label: bool,
) -> Element {
    let id = dioxus::core::current_scope_id().0;
    let mut open = use_signal(|| false);
    let mut query = use_signal(String::new);
    let mut cursor = use_signal(|| 0usize);
    let disabled = disabled || options.is_empty();
    use_effect(use_reactive((&disabled,), move |(disabled,)| {
        if disabled && *open.peek() {
            open.set(false);
        }
    }));
    let options = Rc::new(options);
    let choice = options.iter().position(|(key, _)| *key == value);
    let caption = choice
        .map(|i| options[i].1.as_str())
        .unwrap_or(if options.is_empty() {
            "Нет вариантов"
        } else {
            "Выбрать"
        });
    let searchable = options.len() >= 8;
    let filter = query.read().trim().to_lowercase();
    let visible: Vec<_> = options
        .iter()
        .enumerate()
        .filter(|(_, (_, name))| filter.is_empty() || name.to_lowercase().contains(&filter))
        .map(|(i, _)| i)
        .collect();
    let position = cursor().min(visible.len().saturating_sub(1));
    let active = visible.get(position).map(|i| format!("qc-option-{id}-{i}"));
    let show = EventHandler::new(move |_| {
        if disabled {
            return;
        }
        query.set(String::new());
        cursor.set(choice.unwrap_or(0));
        open.set(true);
    });
    let close = EventHandler::new(move |_| {
        document::eval(&format!("document.getElementById('qc-dialog-{id}')?.close(); document.getElementById('qc-trigger-{id}')?.focus({{preventScroll:true}})"));
        open.set(false);
    });
    let choose = EventHandler::new(move |key: String| {
        close.call(());
        onchange.call(key);
    });
    let keyboard_options = options.clone();
    let indices = visible.clone();
    let navigate = EventHandler::new(move |(event, editing): (KeyboardEvent, bool)| {
        if indices.is_empty() {
            if event.key() == Key::Enter {
                event.prevent_default();
            }
            return;
        }
        let last = indices.len() - 1;
        let next = match event.key() {
            Key::ArrowDown => (position + 1).min(last),
            Key::ArrowUp => position.saturating_sub(1),
            Key::Home if !editing => 0,
            Key::End if !editing => last,
            key if key == Key::Enter || (!editing && key == Key::Character(" ".to_owned())) => {
                event.prevent_default();
                choose.call(keyboard_options[indices[position]].0.clone());
                return;
            }
            Key::Character(key)
                if !editing && !event.modifiers().ctrl() && !event.modifiers().meta() =>
            {
                if searchable {
                    query.set(key);
                    cursor.set(0);
                    document::eval(&format!(
                        "document.getElementById('qc-search-{id}')?.focus()"
                    ));
                    event.prevent_default();
                    return;
                }
                let prefix = key.to_lowercase();
                let Some(found) = (1..=indices.len())
                    .map(|offset| (position + offset) % indices.len())
                    .find(|&i| {
                        keyboard_options[indices[i]]
                            .1
                            .to_lowercase()
                            .starts_with(&prefix)
                    })
                else {
                    return;
                };
                found
            }
            _ => return,
        };
        event.prevent_default();
        cursor.set(next);
        document::eval(&format!("document.getElementById('qc-list-{id}')?.querySelectorAll('[role=option]')[{next}]?.scrollIntoView({{block:'nearest'}})"));
    });
    rsx! {
        div { class: "qc-select",
            label { class: if hide_label { "sr-only" } else { "" }, id: "qc-label-{id}", r#for: "qc-trigger-{id}", "{label}" }
            button { class: "qc-select-trigger", id: "qc-trigger-{id}", r#type: "button", role: "combobox",
                disabled, aria_labelledby: "qc-label-{id}", aria_describedby: "qc-value-{id}",
                aria_haspopup: "dialog", aria_expanded: open(), aria_controls: if open() { Some(format!("qc-dialog-{id}")) } else { None },
                onclick: move |_| show.call(()),
                onkeydown: move |event| {
                    if matches!(event.key(), Key::ArrowUp | Key::ArrowDown) {
                        event.prevent_default(); show.call(());
                    }
                },
                span { id: "qc-value-{id}", title: "{caption}", "{caption}" } Icon { name: "chevron", size: 16 }
            }
            if open() && !disabled {
                dialog { class: "qc-select-popover", id: "qc-dialog-{id}", aria_labelledby: "qc-title-{id}",
                    onmounted: move |_| { document::eval(&OPEN_PICKER.replace("$id", &id.to_string())); },
                    oncancel: move |e| { e.prevent_default(); close.call(()); },
                    onkeydown: move |e| { if e.key() == Key::Escape { e.prevent_default(); e.stop_propagation(); close.call(()); } },
                    onclick: move |_| close.call(()),
                    div { class: "qc-select-panel", onclick: move |e| e.stop_propagation(),
                        header { class: "qc-select-heading",
                            strong { id: "qc-title-{id}", "{label}" }
                            button { r#type: "button", class: "qc-picker-close", aria_label: "Закрыть выбор", onclick: move |_| close.call(()), Icon { name: "close", size: 16 } }
                        }
                        if searchable {
                            div { class: "qc-select-search", Icon { name: "search", size: 16 }
                                input { class: "qc-input", id: "qc-search-{id}", r#type: "search", placeholder: "Найти в списке",
                                    aria_label: "Найти в списке", autocomplete: "off", role: "combobox", aria_controls: "qc-list-{id}", aria_expanded: "true",
                                    aria_activedescendant: active.clone(), value: "{query}",
                                    oninput: move |e| { query.set(e.value()); cursor.set(0); },
                                    onkeydown: move |e| navigate.call((e, true)) }
                            }
                        }
                        div { id: "qc-list-{id}", class: "qc-select-list", role: "listbox", tabindex: "0",
                            aria_labelledby: "qc-title-{id}", aria_activedescendant: active, onkeydown: move |e| navigate.call((e, false)),
                            for (pos, &i) in visible.iter().enumerate() {
                                if let Some(group) = groups.get(i).filter(|group| !group.is_empty() && (pos == 0 || groups.get(visible[pos-1]) != Some(group))) {
                                    div { class: "qc-select-group", role: "presentation", "{group}" }
                                }
                                div { class: "qc-select-option", role: "option", id: "qc-option-{id}-{i}", aria_selected: choice == Some(i), aria_label: groups.get(i).filter(|group| !group.is_empty()).map(|group| format!("{}, {}", options[i].1, group)), "data-cursor": pos == position,
                                    onclick: { let key = options[i].0.clone(); move |_| choose.call(key.clone()) },
                                    span { "{options[i].1}" }
                                    if choice == Some(i) { Icon { name: "check", size: 17 } }
                                }
                            }
                        }
                        if visible.is_empty() { p { class: "qc-select-empty", role: "status", "Ничего не найдено" } }
                    }
                }
            }
        }
    }
}

// Use the top layer so a station card's overflow or stacking context cannot clip the list.
// Read the trigger bounds once on open. Small screens use the bottom sheet in CSS.
const OPEN_PICKER: &str = r#"
const trigger = document.getElementById('qc-trigger-$id');
const dialog = document.getElementById('qc-dialog-$id');
if (dialog && trigger && !dialog.open) {
    const rect = trigger.getBoundingClientRect();
    const above = rect.top - 16;
    const below = innerHeight - rect.bottom - 16;
    dialog.style.setProperty('--qc-left', rect.left + 'px');
    dialog.style.setProperty('--qc-width', Math.max(260, rect.width) + 'px');
    const topSide = below < 260 && above > below;
    dialog.style.setProperty('--qc-room', Math.max(160, topSide ? above : below) + 'px');
    if (topSide) dialog.style.setProperty('--qc-bottom', (innerHeight - rect.top + 6) + 'px');
    else dialog.style.setProperty('--qc-top', (rect.bottom + 6) + 'px');
    dialog.showModal();
    const list = dialog.querySelector('[role=listbox]');
    const search = dialog.querySelector('input');
    const initial = search && !matchMedia('(pointer: coarse)').matches ? search : list;
    initial.focus({ preventScroll: true });
    list.querySelector('[aria-selected=true]')?.scrollIntoView({block: 'nearest'});
}
"#;
