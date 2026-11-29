//! Telegram responses and errors are decoded here so token-bearing URLs never enter logs or the UI.
use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

const ENDPOINT: &str = "https://api.telegram.org";

pub(super) struct Bot(Client);

#[derive(Clone, Copy)]
pub(super) struct Failure {
    pub edit_missing: bool,
    not_modified: bool,
    pub message: &'static str,
    pub retry: u64,
    pub rate_limit: Option<u64>,
}

impl Failure {
    fn new(code: u64, retry: Option<u64>) -> Self {
        Self {
            edit_missing: false,
            not_modified: false,
            message: match code {
                401 | 404 => "Telegram не принял токен. Проверьте его в BotFather.",
                409 => "Telegram уже получает команды через webhook или другой экземпляр бота.",
                429 => "Telegram ограничил частоту запросов. Повторим подключение позже.",
                _ => "Telegram сейчас недоступен. Проверьте подключение сервера.",
            },
            retry: retry.unwrap_or(5).max(1),
            rate_limit: (code == 429).then(|| retry.unwrap_or(5).max(1)),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Update {
    pub update_id: i64,
    #[serde(default)]
    message: Option<Value>,
    #[serde(default)]
    callback_query: Option<Value>,
}

pub(super) struct Input<'a> {
    pub chat: i64,
    sender: &'a Value,
    pub text: &'a str,
    file: Option<&'a Value>,
    pub reply_to: Option<i64>,
    pub intercom_reply: bool,
    pub voice: Option<&'a Value>,
    pub callback: Option<&'a str>,
}

impl Input<'_> {
    pub fn display_name(&self) -> String {
        let full_name = ["first_name", "last_name"]
            .iter()
            .filter_map(|k| self.sender[k].as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let name: String = full_name.chars().filter(|c| {
            !c.is_control() && !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }).take(64).collect();
        if name.trim().is_empty() {
            "Пользователь Telegram".into()
        } else {
            name
        }
    }
}

impl Update {
    pub fn input(&self, recovering: bool) -> Option<Input<'_>> {
        let (message, sender, text, callback) = if let Some(query) = self.callback_query.as_ref() {
            let message = &query["message"];
            (
                message,
                &query["from"],
                query["data"].as_str()?,
                Some(query["id"].as_str()?),
            )
        } else {
            let message = self.message.as_ref()?;
            if message.get("pinned_message").is_some() {
                return None;
            }
            let age = chrono::Utc::now()
                .timestamp()
                .saturating_sub(message["date"].as_i64()?);
            if age < 0 || (!recovering && age > 120) {
                return None;
            }
            // A forwarded voice note can carry someone else's command in its caption.
            let text = if message["voice"].is_object() {
                "/voice"
            } else {
                message["text"].as_str().or_else(|| message["caption"].as_str()).unwrap_or("/menu")
            };
            (message, &message["from"], text, None)
        };
        let chat = message["chat"]["id"].as_i64()?;
        if message["chat"]["type"] != "private"
            || sender["is_bot"] != false
            || sender["id"].as_i64() != Some(chat)
            || chat <= 0
        {
            return None;
        }
        Some(Input {
            chat,
            reply_to: message["reply_to_message"]["message_id"].as_i64(),
            intercom_reply: message["reply_to_message"]["from"]["is_bot"] == true
                && message["reply_to_message"]["text"].as_str().is_some_and(|text| text.starts_with(super::intercom::PROMPT)),
            sender,
            text,
            callback,
            voice: if callback.is_none() {
                message.get("voice")
            } else {
                None
            },
            file: if callback.is_some() {
                None
            } else {
                message.get("audio").or_else(|| message.get("document"))
            },
        })
    }
}

pub(super) struct BookUpload<'a> {
    bot: &'a Bot,
    token: &'a str,
    file: &'a Value,
}

impl BookUpload<'_> {
    pub async fn import(
        self,
        api: &crate::api::ApiState,
        duid: &str,
        title: &str,
    ) -> Result<String, String> {
        const LIMIT: u64 = 20 * 1024 * 1024;
        let too_large = "Через Telegram можно загрузить до 20 МБ. Для больших книг используйте загрузку в пульте.";
        let name = self.file["file_name"]
            .as_str()
            .and_then(|s| s.rsplit(['/', '\\']).next())
            .filter(|n| !n.is_empty() && n.len() <= 255 && !n.chars().any(char::is_control))
            .ok_or("У файла нет допустимого имени.")?;
        let bytes = self
            .bot
            .file_bytes(self.token, self.file, LIMIT, too_large)
            .await?;
        crate::spoken::import_book(api, duid, name, title, bytes).await?;
        Ok("Аудиокнига добавлена. Откройте /music books.".into())
    }
}

impl Bot {
    pub(super) async fn file_bytes(
        &self,
        token: &str,
        file: &Value,
        limit: u64,
        too_large: &str,
    ) -> Result<Vec<u8>, String> {
        let id = file["file_id"].as_str().ok_or("Файл недоступен.")?;
        if file["file_size"].as_u64().is_some_and(|s| s > limit) {
            return Err(too_large.into());
        }
        let meta = self
            .request(token, "getFile", json!({"file_id":id}), 9)
            .await
            .map_err(|e| e.message)?;
        if meta["file_size"].as_u64().is_some_and(|s| s > limit) {
            return Err(too_large.into());
        }
        let path = meta["file_path"]
            .as_str()
            .filter(|p| {
                p.split('/').all(|x| {
                    !x.is_empty()
                        && x != "."
                        && x != ".."
                        && x.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                })
            })
            .ok_or("Telegram не вернул файл.")?;
        let mut response = self
            .0
            .get(format!("{ENDPOINT}/file/bot{token}/{path}"))
            .timeout(Duration::from_secs(25))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| "Не удалось скачать файл из Telegram.")?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Загрузка файла прервалась.")?
        {
            if (bytes.len() + chunk.len()) as u64 > limit {
                return Err(too_large.into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub fn upload<'a>(&'a self, token: &'a str, input: &Input<'a>) -> Option<BookUpload<'a>> {
        input.file.map(|file| BookUpload {
            bot: self,
            token,
            file,
        })
    }

    pub fn new() -> Self {
        Self(
            Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(6))
                .build()
                .expect("Telegram HTTP client"),
        )
    }

    async fn request(
        &self,
        token: &str,
        method: &str,
        body: Value,
        timeout: u64,
    ) -> Result<Value, Failure> {
        let response = self
            .0
            .post(format!("{ENDPOINT}/bot{token}/{method}"))
            .json(&body)
            .timeout(Duration::from_secs(timeout))
            .send()
            .await
            .map_err(|_| Failure::new(0, None))?;
        Self::decode(response).await
    }

    async fn decode(response: reqwest::Response) -> Result<Value, Failure> {
        let code = u64::from(response.status().as_u16());
        let result: Value = response
            .json()
            .await
            .map_err(|_| Failure::new(code, None))?;
        if result["ok"] != true {
            let mut error = Failure::new(
                result["error_code"].as_u64().unwrap_or(code),
                result["parameters"]["retry_after"].as_u64(),
            );
            let description = result["description"].as_str().unwrap_or("");
            if code == 400 {
                error.not_modified = description.contains("message is not modified");
                error.edit_missing = description.contains("message to edit not found")
                    || description.contains("message can't be edited");
            }
            return Err(error);
        }
        Ok(result["result"].clone())
    }

    pub async fn username(&self, token: &str) -> Result<String, Failure> {
        let me = self.request(token, "getMe", json!({}), 9).await?;
        me["username"]
            .as_str()
            .filter(|s| {
                me["is_bot"] == true
                    && !s.is_empty()
                    && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
            .map(str::to_owned)
            .ok_or_else(|| Failure::new(401, None))
    }

    pub async fn updates(
        &self,
        token: &str,
        offset: i64,
        wait_seconds: u8,
    ) -> Result<Vec<Update>, Failure> {
        let result = self.request(token, "getUpdates", json!({
            "offset": offset, "limit": if offset == -1 {1} else {25}, "timeout": wait_seconds,
            "allowed_updates":["message","callback_query"]
        }), u64::from(wait_seconds) + 10).await?;
        serde_json::from_value(result).map_err(|_| Failure::new(0, None))
    }

    pub async fn clear_queue(&self, token: &str) -> Result<i64, Failure> {
        Ok(self
            .updates(token, -1, 0)
            .await?
            .last()
            .map(|u| u.update_id + 1)
            .unwrap_or(0))
    }

    pub async fn menu(&self, token: &str) {
        let commands: Vec<_> = super::commands::MENU
            .iter()
            .map(|(c, d)| json!({"command":c,"description":d}))
            .collect();
        let _ = self
            .request(
                token,
                "setMyCommands",
                json!({"scope":{"type":"all_private_chats"},"commands":commands}),
                7,
            )
            .await;
    }

    pub async fn ack(&self, token: &str, id: &str) {
        let _ = self
            .request(
                token,
                "answerCallbackQuery",
                json!({"callback_query_id":id}),
                5,
            )
            .await;
    }

    pub async fn edit(
        &self,
        token: &str,
        chat: i64,
        message: i64,
        reply: &super::commands::Reply,
    ) -> Result<(), Failure> {
        let mut body = Self::text_message(chat, reply);
        body["message_id"] = json!(message);
        match self.request(token, "editMessageText", body, 9).await {
            Err(e) if e.not_modified => Ok(()),
            result => result.map(|_| ()),
        }
    }

    pub async fn pin(
        &self,
        token: &str,
        chat: i64,
        message: i64,
        pin: bool,
    ) -> Result<(), Failure> {
        let (method, body) = if pin {
            (
                "pinChatMessage",
                json!({"chat_id":chat,"message_id":message,"disable_notification":true}),
            )
        } else {
            (
                "unpinChatMessage",
                json!({"chat_id":chat,"message_id":message}),
            )
        };
        self.request(token, method, body, 9).await.map(|_| ())
    }

    fn text_message(chat: i64, reply: &super::commands::Reply) -> Value {
        let keyboard: Vec<Vec<_>> = reply
            .keyboard
            .iter()
            .map(|row| {
                row.iter()
                    .map(|(text, data)| json!({"text":text,"callback_data":data}))
                    .collect()
            })
            .collect();
        json!({"chat_id":chat,"text": reply.text.chars().take(4096).collect::<String>(),
              "reply_markup":{"inline_keyboard":keyboard}})
    }

    pub async fn prompt_voice(&self, token: &str, chat: i64, text: &str) -> Result<i64, Failure> {
        let result = self.request(token, "sendMessage", json!({"chat_id":chat,"text":text,"reply_markup":{"force_reply":true}}), 9).await?;
        result["message_id"].as_i64().filter(|id| *id > 0).ok_or_else(|| Failure::new(0, None))
    }

    pub async fn send(
        &self,
        token: &str,
        chat: i64,
        reply: super::commands::Reply,
    ) -> Result<i64, Failure> {
        let body = Self::text_message(chat, &reply);
        let result = if let Some(file) = reply.attachment {
            let (method, field) = if file.mime == "audio/mpeg" {
                ("sendAudio", "audio")
            } else {
                ("sendDocument", "document")
            };
            let part = reqwest::multipart::Part::bytes(file.bytes)
                .file_name(file.filename)
                .mime_str(&file.mime)
                .map_err(|_| Failure::new(0, None))?;
            let mut form = reqwest::multipart::Form::new()
                .text("chat_id", chat.to_string())
                .text("caption", reply.text.chars().take(1024).collect::<String>())
                .part(field, part);
            if let Some(keyboard) = body.get("reply_markup") {
                form = form.text("reply_markup", keyboard.to_string());
            }
            let response = self
                .0
                .post(format!("{ENDPOINT}/bot{token}/{method}"))
                .multipart(form)
                .timeout(Duration::from_secs(35))
                .send()
                .await
                .map_err(|_| Failure::new(0, None))?;
            Self::decode(response).await?
        } else {
            self.request(token, "sendMessage", body, 9).await?
        };
        result["message_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| Failure::new(0, None))
    }
}

impl Update {
    pub(super) fn callback_message_id(&self) -> Option<i64> {
        self.callback_query.as_ref()?["message"]["message_id"]
            .as_i64()
            .filter(|id| *id > 0)
    }
}
