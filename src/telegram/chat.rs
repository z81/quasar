//! Handle an admitted private interaction after its update has been durably claimed.
use super::{
    access,
    bot::{self, Bot},
    commands::{self, Reply},
    panel, voice, Controller, Settings,
};

async fn send(ctx: &Controller, token: &str, chat: i64, reply: Reply) {
    if let Err(e) = ctx.bot.send(token, chat, reply).await {
        *ctx.issue.lock().unwrap() = Some(e.message);
    }
}

pub(super) async fn send_access_replies(
    ctx: &Controller,
    s: &mut Settings,
    i: &bot::Input<'_>,
    message_id: Option<i64>,
    replies: Vec<(i64, Reply)>,
) {
    for (chat, reply) in replies {
        if Some(i.chat) == s.chat && chat != i.chat {
            ctx.voice_choices.clear(chat);
            s.intercom.remove(&chat);
            let allowed = access::grants(s, chat).is_some();
            if let Some(p) = s.panels.get_mut(&chat) {
                if let Some(id) = p.message {
                    let mut note = Reply::new(if allowed {
                        "Права обновлены."
                    } else {
                        "Доступ отозван."
                    });
                    if allowed {
                        note.row(&[("Открыть пульт", "/menu")]);
                    }
                    let _ = ctx.bot.edit(&s.token, chat, id, &note).await;
                }
                p.home = false;
                if !allowed {
                    s.panels.remove(&chat);
                }
            }
        }
        // An approval editor owns its own message; the dashboard stays on its current screen.
        if chat == i.chat && s.chat == Some(chat) && !reply.keyboard.is_empty() {
            if let Some(id) =
                message_id.filter(|id| Some(*id) != s.panels.get(&chat).and_then(|p| p.message))
            {
                match ctx.bot.edit(&s.token, chat, id, &reply).await {
                    Ok(()) => continue,
                    Err(e) if e.edit_missing => {}
                    Err(e) => {
                        *ctx.issue.lock().unwrap() = Some(e.message);
                        continue;
                    }
                }
            }
        }
        send(ctx, &s.token, chat, reply).await;
    }
}

pub(super) async fn respond(
    ctx: &Controller,
    s: &mut Settings,
    i: &bot::Input<'_>,
    message_id: Option<i64>,
    grants: &access::Grants,
    original: &str,
    first_pair: bool,
    recording: Option<super::intercom::Prompt>,
) {
    if let Some(args) = original.strip_prefix("/hanotice ") {
        let reply = if s.chat == Some(i.chat) && i.callback.is_some() {
            super::home_notices::respond(ctx, s, args).await
        } else {
            Reply::new("Эта кнопка доступна владельцу в сообщении об устройстве.")
        };
        send(ctx, &s.token, i.chat, reply).await;
        return;
    }
    if recording.is_some() || super::intercom::handles(s, i, original) {
        let reply = match super::intercom::handle(ctx, s, i, grants, original, recording).await {
            Ok(reply) => reply,
            Err(error) => Some(Reply::new(error)),
        };
        if let Some(reply) = reply {
            send(ctx, &s.token, i.chat, reply).await;
        }
        return;
    }
    let selected = s.selected_for(i.chat).map(str::to_owned);
    let command = match resolve_voice(ctx, s, i, grants, selected.as_deref(), original).await {
        Ok(command) => command,
        Err(reply) => {
            send(ctx, &s.token, i.chat, reply).await;
            return;
        }
    };
    let (cmd, args) = commands::split(&command);
    let existing = s.panels.remove(&i.chat);
    let had_panel = existing.is_some();
    let mut panel = existing.unwrap_or_default();
    let on_board = message_id.is_some_and(|id| Some(id) == panel.message);
    let in_panel = on_board
        || matches!(
            cmd,
            "/menu" | "/panel" | "/start" | "/pinpanel" | "/shortcuts" | "/quick"
        );
    let mut reply = commands::handle(
        ctx,
        grants,
        &mut panel,
        selected.as_deref(),
        &command,
        ctx.bot.upload(&s.token, i),
        in_panel,
    )
    .await;
    if let Some(id) = reply.selected.clone() {
        s.intercom.remove(&i.chat);
        if Some(i.chat) == s.chat {
            s.selected = Some(id.clone());
        } else if let Some(member) = s.members.get_mut(&i.chat) {
            member.selected = Some(id.clone());
        }
        if in_panel {
            reply = commands::handle(ctx, grants, &mut panel, Some(&id), "/menu", None, true).await;
        }
    }
    if first_pair {
        reply.text.insert_str(0, "Вы привязаны как владелец.\n\n");
    }
    if Some(i.chat) == s.chat
        && (reply.home || matches!(cmd, "/start" | "/help" | "/menu" | "/sections"))
    {
        reply.row(&[("Доступ пользователей", "/users")]);
    }
    if in_panel && reply.attachment.is_none() {
        if !reply.home
            && !reply
                .keyboard
                .iter()
                .flatten()
                .any(|(_, data)| data == "/menu")
            && !matches!(cmd, "/menu" | "/start" | "/panel")
        {
            reply.row(&[("‹ Пульт", "/menu")]);
        }
        match deliver_panel(&ctx.bot, &s.token, i.chat, &mut panel, reply).await {
            Ok(()) if cmd == "/pinpanel" => {
                let pinned = args != "off";
                if let Some(id) = panel.message {
                    match ctx.bot.pin(&s.token, i.chat, id, pinned).await {
                        Ok(()) => {
                            panel.pinned = pinned;
                            let mut home = commands::handle(
                                ctx,
                                grants,
                                &mut panel,
                                s.selected_for(i.chat),
                                "/menu",
                                None,
                                true,
                            )
                            .await;
                            if Some(i.chat) == s.chat {
                                home.row(&[("Доступ пользователей", "/users")]);
                            }
                            if let Err(e) =
                                deliver_panel(&ctx.bot, &s.token, i.chat, &mut panel, home).await
                            {
                                *ctx.issue.lock().unwrap() = Some(e.message);
                            }
                        }
                        Err(e) => {
                            *ctx.issue.lock().unwrap() = Some(e.message);
                            send(
                                ctx,
                                &s.token,
                                i.chat,
                                Reply::new("Telegram не смог изменить закрепление пульта."),
                            )
                            .await;
                        }
                    }
                }
            }
            Ok(()) => {}
            Err(e) => *ctx.issue.lock().unwrap() = Some(e.message),
        }
    } else {
        send(ctx, &s.token, i.chat, reply).await;
    }
    if had_panel || in_panel || panel.message.is_some() {
        s.panels.insert(i.chat, panel);
    }
}

async fn deliver_panel(
    bot: &Bot,
    token: &str,
    chat: i64,
    p: &mut panel::Panel,
    reply: commands::Reply,
) -> Result<(), bot::Failure> {
    let digest = panel::fingerprint(&reply);
    let home = reply.home;
    let mut replace = p.message.is_none();
    if let Some(id) = p.message {
        match bot.edit(token, chat, id, &reply).await {
            Ok(()) => {}
            Err(e) if e.edit_missing => {
                replace = true;
            }
            Err(e) => return Err(e),
        }
    }
    if replace {
        p.message = Some(bot.send(token, chat, reply).await?);
        p.pinned = false;
    }
    p.home = home;
    p.digest = digest;
    Ok(())
}

async fn resolve_voice(
    ctx: &Controller,
    s: &Settings,
    input: &bot::Input<'_>,
    grants: &access::Grants,
    selected: Option<&str>,
    original: &str,
) -> Result<String, commands::Reply> {
    use commands::Reply;
    let (cmd, args) = commands::split(original);
    let (duid, command) = if let Some(file) = input.voice {
        let stations = ctx
            .api
            .storage
            .list()
            .await
            .map_err(|_| Reply::new("Список колонок недоступен."))?;
        if !stations.iter().any(|s| grants.station(&s.duid)) {
            return Err(Reply::new("Нет доступных колонок."));
        }
        let transcript = voice::recognize(&ctx.api, &ctx.bot, &s.token, file)
            .await
            .map_err(Reply::new)?;
        let intent = voice::interpret(&ctx.api, &transcript, &stations, grants, selected)
            .await
            .map_err(Reply::new)?;
        match intent.action {
            voice::Action::Command(command) => (intent.station, command),
            voice::Action::MusicChoice(query) => {
                if !grants.command("/music", "") {
                    return Err(Reply::new("Управление музыкой недоступно."));
                }
                return Err(ctx.voice_choices.offer(input.chat, &intent.station, &query));
            }
        }
    } else if cmd == "/vsource" {
        if !grants.command(cmd, args) {
            return Err(Reply::new("Управление музыкой недоступно."));
        }
        ctx.voice_choices
            .resolve(input.chat, args)
            .map_err(Reply::new)?
    } else {
        return Ok(original.to_owned());
    };
    let (operation, args) = commands::split(&command);
    if !grants.station(&duid) || !grants.command(operation, args) {
        return Err(Reply::new("Эта команда недоступна с вашими правами."));
    }
    Ok(format!("!{} {command}", commands::station_id_key(&duid)))
}
