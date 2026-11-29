//! Telegram responses and errors are decoded here so token-bearing URLs never enter logs or the UI.
use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};

const ENDPOINT: &str = "https://api.telegram.org";

pub(super) struct Bot(Client);

#[derive(Clone, Copy)]
pub(super) struct Failure {
    pub message: &'static str,
    pub retry: u64,
}

impl Failure {
    fn new(code: u64, retry: Option<u64>) -> Self {
        Self {
            message: match code {
                401 | 404 => "Telegram не принял токен. Проверьте его в BotFather.",
                409 => "Telegram уже получает команды через webhook или другой экземпляр бота.",
                429 => "Telegram ограничил частоту запросов. Повторим подключение позже.",
                _ => "Telegram сейчас недоступен. Проверьте подключение сервера.",
            },
            retry: retry.unwrap_or(5).max(1),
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
    pub text: &'a str,
    pub callback: Option<&'a str>,
}

impl Update {
    pub fn input(&self) -> Option<Input<'_>> {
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
            let age = chrono::Utc::now()
                .timestamp()
                .saturating_sub(message["date"].as_i64()?);
            if !(0..=120).contains(&age) {
                return None;
            }
            (message, &message["from"], message["text"].as_str()?, None)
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
            text,
            callback,
        })
    }
}

impl Bot {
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
        let code = u64::from(response.status().as_u16());
        let result: Value = response
            .json()
            .await
            .map_err(|_| Failure::new(code, None))?;
        if result["ok"] != true {
            return Err(Failure::new(
                result["error_code"].as_u64().unwrap_or(code),
                result["parameters"]["retry_after"].as_u64(),
            ));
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
        tail: bool,
    ) -> Result<Vec<Update>, Failure> {
        let result = self.request(token, "getUpdates", json!({
            "offset": offset, "limit": if tail {1} else {25}, "timeout": if tail {0} else {25},
            "allowed_updates":["message","callback_query"]
        }), if tail { 9 } else { 35 }).await?;
        serde_json::from_value(result).map_err(|_| Failure::new(0, None))
    }

    pub async fn clear_queue(&self, token: &str) -> Result<i64, Failure> {
        Ok(self
            .updates(token, -1, true)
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

    pub async fn send(
        &self,
        token: &str,
        chat: i64,
        reply: super::commands::Reply,
    ) -> Result<(), Failure> {
        let mut body =
            json!({"chat_id":chat,"text":reply.text.chars().take(4096).collect::<String>()});
        if !reply.keyboard.is_empty() {
            let rows: Vec<Vec<_>> = reply
                .keyboard
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|(text, data)| json!({"text":text,"callback_data":data}))
                        .collect()
                })
                .collect();
            body["reply_markup"] = json!({"inline_keyboard":rows});
        }
        self.request(token, "sendMessage", body, 9)
            .await
            .map(|_| ())
    }
}
