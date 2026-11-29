use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

/// One station-verified provider URL for the lifetime of an alarm or preview.
#[derive(Clone)]
pub(crate) struct ScheduledPlayer {
    client: reqwest::Client,
    url: reqwest::Url,
    duid: String,
    track_key: &'static str,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Starting,
    Playing,
    Ended,
}

impl ScheduledPlayer {
    pub(super) fn new(
        client: reqwest::Client,
        url: reqwest::Url,
        duid: &str,
        track_key: &'static str,
    ) -> Self {
        Self {
            client,
            url,
            duid: duid.to_owned(),
            track_key,
        }
    }

    async fn request(&self, body: Value, play: bool) -> Result<Value> {
        let request = self
            .client
            .post(self.url.clone())
            .json(&body)
            .timeout(std::time::Duration::from_secs(5))
            .send()
            .await;
        let response = match request {
            Err(e) if play && e.is_connect() => return Ok(json!({"started":false})),
            result => result.context("Нет подтверждения от музыкального моста")?,
        };
        if play && matches!(response.status().as_u16(), 401 | 403 | 404 | 405) {
            return Ok(json!({"started":false}));
        }
        ensure!(
            response.status().is_success(),
            "Музыкальный мост не подтвердил команду"
        );
        let result: Value = response
            .json()
            .await
            .context("Некорректный ответ музыкального моста")?;
        ensure!(
            result["duid"] == self.duid,
            "Музыкальный мост ответил для другой колонки"
        );
        Ok(result)
    }

    pub(crate) async fn play(&self, run_id: &str, track: &str) -> Result<bool> {
        let body = json!({"action":"schedule_play", "run_id":run_id, (self.track_key):track});
        self.request(body, true).await?["started"]
            .as_bool()
            .context("Музыкальный мост не подтвердил запуск")
    }

    pub(crate) async fn stop(&self, run_id: &str) -> Result<()> {
        let body = json!({"action":"schedule_stop", "run_id":run_id});
        ensure!(
            self.request(body, false).await?["stopped"] == true,
            "Музыкальный мост не подтвердил остановку"
        );
        Ok(())
    }

    pub(crate) async fn phase(&self, run_id: &str) -> Result<Phase> {
        let body = json!({"action":"schedule_status", "run_id":run_id});
        serde_json::from_value(self.request(body, false).await?["phase"].clone())
            .context("Музыкальный мост не подтвердил состояние трека")
    }
}
