use crate::stations::StationSummary;

pub(super) fn normalize(text: &str) -> String {
    let text = text.to_lowercase().replace('ё', "е");
    text.split_whitespace()
        .map(|w| w.trim_matches(['.', ',', '!', '?', '«', '»', '"']))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn prefixes<'a>(input: &'a str, phrases: &[&str]) -> Option<&'a str> {
    phrases.iter().find_map(|prefix| {
        if input == *prefix {
            Some("")
        } else {
            input.strip_prefix(prefix)?.strip_prefix(' ')
        }
    })
}

// Quasar names are editable. Match their common Russian location forms without a room catalog.
fn name_word(name: &str, spoken: &str) -> bool {
    if name == spoken {
        return true;
    }
    for (ending, forms) in [
        ("ая", &["ой", "ую"][..]),
        ("яя", &["ей", "юю"]),
        ("ий", &["ем", "ом"]),
        ("ый", &["ом"]),
        ("ой", &["ом"]),
        ("ия", &["ии", "ию"]),
        ("ья", &["ье", "ью"]),
        ("я", &["е", "ю"]),
        ("а", &["е", "у"]),
        ("ь", &["и", "е"]),
        ("й", &["е"]),
    ] {
        if let Some(stem) = name.strip_suffix(ending) {
            return forms
                .iter()
                .any(|form| spoken.strip_suffix(form) == Some(stem));
        }
    }
    spoken.strip_suffix('е') == Some(name)
}

fn name_matches(name: &str, spoken: &str) -> bool {
    let name = normalize(name);
    let short = prefixes(&name, &["яндекс станция", "станция", "колонка"]).unwrap_or(&name);
    let location = name
        .rsplit_once(" на ")
        .or_else(|| name.rsplit_once(" в "))
        .map(|(_, v)| v);
    let names = [Some(name.as_str()), Some(short), location];
    names.iter().copied().flatten().any(|variant| {
        let mut source = variant.split_whitespace();
        spoken
            .split_whitespace()
            .all(|w| source.next().is_some_and(|n| name_word(n, w)))
            && source.next().is_none()
    })
}

pub(super) fn target<'a, 'b>(
    input: &'a str,
    stations: &'b [StationSummary],
    grants: &super::super::access::Grants,
    selected: Option<&str>,
) -> Result<(&'b StationSummary, &'a str), String> {
    let mut text = prefixes(input, &["алиса", "яндекс", "ясмина"]).unwrap_or(input);
    text = text.strip_prefix("пожалуйста ").unwrap_or(text);
    text = text.strip_suffix(" пожалуйста").unwrap_or(text);
    let missing = "Такой доступной колонки нет. Проверьте название в /devices.";
    let named = |name: &str| {
        let mut matches = stations
            .iter()
            .filter(|s| s.duid != "all" && name_matches(&s.name, name))
            .peekable();
        let exists = matches.peek().is_some();
        let mut allowed = matches.filter(|s| grants.station(&s.duid));
        let first = allowed.next();
        if allowed.next().is_some() {
            return Err("У нескольких доступных колонок это название. Выберите одну в /devices и повторите команду.".to_owned());
        }
        if first.is_none() && exists {
            return Err(missing.to_owned());
        }
        Ok(first)
    };
    for separator in [" на колонке ", " на станции ", " на ", " в "] {
        if let Some((cmd, name)) = text.rsplit_once(separator) {
            if let Some(station) = named(name)? {
                return Ok((station, cmd));
            }
            if separator.contains("колонке") || separator.contains("станции") {
                return Err(missing.into());
            }
        }
    }
    if let Some(located) = prefixes(text, &["на колонке", "на станции", "на", "в"])
    {
        for (pos, _) in located.match_indices(' ') {
            if let Some(station) = named(&located[..pos])? {
                return Ok((station, &located[pos + 1..]));
            }
        }
        return Err(missing.into());
    }
    let station = stations
        .iter()
        .find(|s| grants.station(&s.duid) && Some(s.duid.as_str()) == selected)
        .or_else(|| {
            let mut available = stations.iter().filter(|s| grants.station(&s.duid));
            let one = available.next()?;
            available.next().is_none().then_some(one)
        })
        .ok_or("Сначала выберите доступную колонку в /devices или назовите её в команде.")?;
    Ok((station, text))
}

pub(super) enum Parsed<'a> {
    Command(String),
    Music(&'a str),
}

fn small_number(word: &str) -> Option<u32> {
    if let Ok(value) = word.parse() {
        return Some(value);
    }
    match word {
        "ноль" | "нуль" => Some(0),
        "один" | "одну" | "одна" => Some(1),
        "два" | "две" => Some(2),
        "три" => Some(3),
        "четыре" => Some(4),
        "пять" => Some(5),
        "шесть" => Some(6),
        "семь" => Some(7),
        "восемь" => Some(8),
        "девять" => Some(9),
        "десять" => Some(10),
        "одиннадцать" => Some(11),
        "двенадцать" => Some(12),
        "тринадцать" => Some(13),
        "четырнадцать" => Some(14),
        "пятнадцать" => Some(15),
        "шестнадцать" => Some(16),
        "семнадцать" => Some(17),
        "восемнадцать" => Some(18),
        "девятнадцать" => Some(19),
        "двадцать" => Some(20),
        "тридцать" => Some(30),
        "сорок" => Some(40),
        "пятьдесят" => Some(50),
        "шестьдесят" => Some(60),
        "семьдесят" => Some(70),
        "восемьдесят" => Some(80),
        "девяносто" => Some(90),
        "сто" => Some(100),
        _ => None,
    }
}

fn amount(text: &str) -> Option<u32> {
    if let Some((high, low)) = text.split_once(' ') {
        let high = small_number(high)?;
        let low = small_number(low)?;
        return ((20..=90).contains(&high) && high % 10 == 0 && (1..=9).contains(&low))
            .then(|| high + low);
    }
    small_number(text)
}

fn music(source: &str, query: &str) -> Result<Parsed<'static>, String> {
    if query.is_empty() || query.len() > 800 {
        return Err("Назовите трек, жанр или исполнителя.".into());
    }
    Ok(Parsed::Command(format!("{source} {query}")))
}

pub(super) fn parse(text: &str) -> Result<Parsed<'_>, String> {
    let unsupported = "Не удалось подобрать команду. Попробуйте «пауза», «громкость тридцать процентов», «включи джаз» или «таймер на десять минут».";
    if text.contains('/') || text.is_empty() {
        return Err(unsupported.into());
    }
    let command = match text {
        "стоп" | "хватит" | "останови музыку" | "выключи музыку" => {
            "/stop"
        }
        "пауза" | "поставь на паузу" | "поставь музыку на паузу" => {
            "/pause"
        }
        "продолжи" | "продолжи музыку" | "включи музыку" | "возобнови музыку" | "сними с паузы" => {
            "/play"
        }
        "следующий" | "дальше" | "следующий трек" | "следующая песня" => {
            "/next"
        }
        "предыдущий" | "назад" | "предыдущий трек" | "предыдущая песня" => {
            "/previous"
        }
        "что играет" | "что сейчас играет" | "состояние колонки" => {
            "/status"
        }
        "громкость" | "какая громкость" => "/volume",
        "громче" | "погромче" | "сделай громче" | "сделай погромче" => "/panelvol +5",
        "тише" | "потише" | "сделай тише" | "сделай потише" => "/panelvol -5",
        "умный дом" => "/home",
        "будильники" => "/alarms",
        "таймеры" => "/timers",
        "напоминания" => "/reminders",
        "погода" | "какая погода" => "/weather",
        "анимации" | "подсветка" => "/anim",
        "сохрани музыку" | "сохрани этот фрагмент" => "/keep",
        _ => "",
    };
    if !command.is_empty() {
        return Ok(Parsed::Command(command.into()));
    }
    if let Some(value) = prefixes(
        text,
        &[
            "установи громкость",
            "поставь громкость",
            "сделай громкость",
            "громкость",
        ],
    ) {
        let value = value
            .strip_prefix("на ")
            .unwrap_or(value)
            .trim_end_matches('%');
        let value = [" процента", " процентов", " процент"]
            .iter()
            .find_map(|s| value.strip_suffix(s))
            .unwrap_or(value)
            .trim();
        let level = amount(value)
            .filter(|n| *n <= 100)
            .ok_or("Назовите громкость от нуля до ста процентов.")?;
        return Ok(Parsed::Command(format!("/volume {level}")));
    }
    if let Some(value) = prefixes(
        text,
        &[
            "поставь таймер",
            "установи таймер",
            "запусти таймер",
            "таймер",
        ],
    ) {
        let value = value.strip_prefix("на ").unwrap_or(value);
        let value = [" минуту", " минуты", " минут"]
            .iter()
            .find_map(|s| value.strip_suffix(s))
            .unwrap_or(value);
        let minutes = amount(value)
            .filter(|n| (1..=1440).contains(n))
            .ok_or("Назовите длительность таймера в минутах.")?;
        return Ok(Parsed::Command(format!("/timer {minutes}")));
    }
    for (prefix, cmd) in [
        ("спроси", "/ask"),
        ("скажи", "/say"),
        ("произнеси", "/say"),
        ("покажи на дисплее", "/anim text"),
        ("какая погода в", "/weather"),
        ("погода в", "/weather"),
    ] {
        if let Some(rest) = prefixes(text, &[prefix]).filter(|v| !v.is_empty()) {
            return Ok(Parsed::Command(format!("{cmd} {rest}")));
        }
    }
    for (prefix, cmd) in [
        ("сгенерируй трек", "/generate"),
        ("сгенерируй музыку", "/generate"),
        ("сгенерируй", "/generate"),
        ("включи нейромузыку", "/radio"),
        ("запусти нейрорадио", "/radio"),
        ("включи нейрорадио", "/radio"),
        ("включи радио", "/radio"),
    ] {
        if let Some(query) = prefixes(text, &[prefix]) {
            return music(cmd, query);
        }
    }
    if let Some(query) = prefixes(
        text,
        &["найди в spotify", "найди в спотифай", "найди в спотифае"],
    ) {
        return music("/music spotify search", query);
    }
    if let Some(query) = prefixes(text, &["включи", "поставь", "сыграй", "играй"])
    {
        for provider in [
            "в spotify",
            "в спотифай",
            "в спотифае",
            "в спотифайе",
            "из spotify",
            "из спотифая",
            "на spotify",
            "на спотифае",
            "spotify",
            "спотифай",
        ] {
            if let Some(rest) = prefixes(query, &[provider]) {
                return music("/music spotify findplay", rest);
            }
            if let Some(rest) = query
                .strip_suffix(provider)
                .and_then(|v| v.strip_suffix(' '))
            {
                return music("/music spotify findplay", rest);
            }
        }
        let query = prefixes(query, &["музыку", "песню", "трек"]).unwrap_or(query);
        if query.len() <= 800
            && !query.is_empty()
            && prefixes(
                query,
                &[
                    "свет",
                    "лампу",
                    "розетку",
                    "отопление",
                    "телевизор",
                    "будильник",
                    "напоминание",
                    "режим",
                    "настройки",
                    "доступ",
                ],
            )
            .is_none()
        {
            return Ok(Parsed::Music(query));
        }
    }
    Err(unsupported.into())
}
