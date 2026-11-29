//! Remote function and state servers (the HTTP protocols of v3rt3p/processor):
//! functions are called by the LLM, state entries are shown to it each turn.

pub(crate) mod scheduled;

use std::collections::HashMap;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::agent::{FunctionDefinition, FunctionKind};

#[derive(Deserialize)]
struct RemoteFunctionCatalogEntry {
    #[serde(default)]
    arguments: HashMap<String, Value>,
    description: String,
    /// Extension of the protocol (TS ignores the key): the LLM gets the
    /// call's response body and continues the turn with it, as with MCP tools
    #[serde(default, rename = "hasResponse")]
    has_response: bool,
    /// Extension of the protocol too: a station directive function (like
    /// smart_speaker_player_pause) the answer carries whenever the function
    /// is called right away, so the station acts with the answer itself
    #[serde(default)]
    directive: Option<String>,
}

pub struct RemoteServers {
    function_urls: Vec<String>,
    /// which server owns each function name (built by `functions`)
    owners: std::sync::RwLock<HashMap<String, String>>,
    state_urls: Vec<String>,
    client: reqwest::Client,
}

#[derive(Deserialize)]
struct StateEntry {
    description: String,
    value: Value,
}

pub(crate) struct PlayerCover {
    pub content_type: String,
    pub body: Vec<u8>,
}

pub(crate) fn is_cover_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl RemoteServers {
    pub fn new(function_urls: Vec<String>, state_urls: Vec<String>) -> Self {
        Self {
            function_urls,
            owners: std::sync::RwLock::new(HashMap::new()),
            state_urls,
            // a hung function/state server must not freeze startup or a dialog turn
            client: reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(5))
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("HTTP client for remote servers"),
        }
    }

    /// Calls the server that owns the given function name; `session_id` and
    /// `metadata` (speaker biometry, server type) describe the dialog, as in
    /// TS. Returns the response body (the result of a has-response function)
    pub async fn call_by_name(
        &self,
        name: &str,
        arguments: &Option<Value>,
        session_id: &str,
        metadata: &Value,
    ) -> anyhow::Result<String> {
        let owner = self
            .owners
            .read()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no remote server owns function '{name}'"))?;
        // like TS: a call without arguments sends an empty object, not null
        let arguments = arguments
            .clone()
            .filter(|arguments| !arguments.is_null())
            .unwrap_or_else(|| json!({}));
        self.call_function(&owner, session_id, metadata, name, &arguments)
            .await
    }

    /// Whether a function server offers `name`
    pub fn owns(&self, name: &str) -> bool {
        self.owners
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(name)
    }

    pub(crate) fn audio_library_client(&self) -> &reqwest::Client { &self.client }

    /// Keep the bridge token on the same configured service.
    fn audio_bridge_url(&self, path: &str) -> Option<reqwest::Url> {
        let owner = self
            .owners
            .read()
            .ok()?
            .get("generated_music_library")?
            .clone();
        let base = reqwest::Url::parse(&owner).ok()?;
        let mut url = base.join(path).ok()?;
        url.set_query(base.query());
        Some(url)
    }

    /// A short renewable lease lets the music worker yield between GPU steps.
    /// Dropping the sender ends renewal, including if a recording is cancelled.
    pub(crate) fn prioritize_speech(&self, speech_url: Option<&str>) -> Option<tokio::sync::oneshot::Sender<()>> {
        use std::time::Duration;

        let endpoint = self.audio_bridge_url("library/speech-priority")?;
        let speech = reqwest::Url::parse(speech_url?).ok()?;
        if speech.host_str() != endpoint.host_str() { return None; }

        let client = self.client.clone();
        let (guard, mut released) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let renew = async {
                loop {
                    let result = client.post(endpoint.clone()).timeout(Duration::from_millis(450)).send().await;
                    if result.is_ok_and(|res| res.status().is_client_error()) { break; }
                    tokio::time::sleep(Duration::from_millis(600)).await;
                }
            };
            tokio::select! { _ = &mut released => {}, _ = renew => {} }
        });
        Some(guard)
    }

    pub(crate) fn generated_library_url(&self, duid: &str, path: &str) -> Option<reqwest::Url> {
        let mut url = self.audio_bridge_url(&format!("library/{path}"))?;
        url.query_pairs_mut().append_pair("duid", duid);
        Some(url)
    }

    pub(crate) async fn generated_track_audio(&self, duid: &str, id: &str) -> Option<Vec<u8>> {
        let url = self.generated_library_url(duid, &format!("{id}.mp3"))?;
        let mut response = self.client.get(url).send().await.ok()?;
        if !response.status().is_success()
            || response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)?
                .to_str()
                .ok()?
                != "audio/mpeg"
        {
            return None;
        }
        // 120 seconds at the generator's fixed 192 kbit/s fits within 3 MiB.
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > 3 * 1024 * 1024 {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        Some(body)
    }

    /// Ok(false) means the provider definitely did not start the track. Once
    /// a start may have reached a provider, a second alarm must not be stacked.
    pub(crate) async fn schedule_music(
        &self,
        duid: &str,
        source: crate::schedules::MusicSource,
        run_id: &str,
        track: Option<&str>,
    ) -> anyhow::Result<bool> {
        let Some(player) = self.scheduled_player(duid, source).await else {
            anyhow::ensure!(track.is_some(), "Музыкальный мост недоступен для остановки");
            return Ok(false);
        };
        match track {
            Some(track) => player.play(run_id, track).await,
            None => player.stop(run_id).await.map(|()| true),
        }
    }

    pub(crate) async fn scheduled_player(
        &self, duid: &str, source: crate::schedules::MusicSource,
    ) -> Option<scheduled::ScheduledPlayer> {
        use crate::schedules::MusicSource;
        let (url, track_key) = match source {
            MusicSource::Generated => (self.generated_library_url(duid, "schedule"), "track_id"),
            MusicSource::Spotify => {
                // Discovery is read-only. If none of the configured bridges
                // confirms this station in time, the alarm can still fall back.
                let mut candidates = self
                    .state_urls
                    .iter()
                    .map(|url| self.spotify_music_url(url, duid, true))
                    .collect::<futures_util::stream::FuturesUnordered<_>>()
                    .filter_map(futures_util::future::ready);
                let url =
                    tokio::time::timeout(std::time::Duration::from_secs(3), candidates.next())
                        .await
                        .ok()
                        .flatten();
                (url, "uri")
            }
        };
        Some(scheduled::ScheduledPlayer::new(self.client.clone(), url?, duid, track_key))
    }

    async fn spotify_music_url(
        &self,
        state_url: &str,
        duid: &str,
        require_scheduler: bool,
    ) -> Option<reqwest::Url> {
        let base = reqwest::Url::parse(state_url).ok()?;
        let mut url = base.join("music").ok()?;
        url.set_query(base.query());
        url.query_pairs_mut().append_pair("duid", duid);
        let mut identity_url = url.clone();
        identity_url.query_pairs_mut().append_pair("op", "identity");
        let identity = self
            .client
            .get(identity_url)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let identity = identity.json::<Value>().await.ok()?;
        (identity["duid"].as_str() == Some(duid)
            && (!require_scheduler || identity["scheduled_playback"] == true))
            .then_some(url)
    }

    /// Rich player operations go only to a configured bridge which explicitly
    /// confirms the selected station. A mutation is sent once and never retried.
    pub(crate) async fn player_music(
        &self,
        duid: &str,
        query: &HashMap<String, String>,
        body: Option<&Value>,
    ) -> Result<Value, (axum::http::StatusCode, String)> {
        use axum::http::StatusCode;
        for state_url in &self.state_urls {
            let Some(mut url) = self.spotify_music_url(state_url, duid, false).await else {
                continue;
            };
            for (key, value) in query {
                url.query_pairs_mut().append_pair(key, value);
            }
            let request = match body {
                Some(body) => self.client.post(url).json(body),
                None => self.client.get(url),
            };
            let mut response = request.send().await.map_err(|_| (
                StatusCode::BAD_GATEWAY,
                "Музыкальный мост недоступен. Результат команды неизвестен; проверьте плеер перед повтором.".into(),
            ))?;
            let status = response.status();
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Ответ музыкального моста прервался".into(),
                )
            })? {
                if bytes.len() + chunk.len() > 1024 * 1024 {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        "Слишком большой ответ музыкального моста".into(),
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| {
                (
                    StatusCode::BAD_GATEWAY,
                    "Непонятный ответ музыкального моста".into(),
                )
            })?;
            if !status.is_success() {
                return Err((
                    StatusCode::CONFLICT,
                    value["error"]
                        .as_str()
                        .unwrap_or("Spotify не выполнил запрос")
                        .chars()
                        .take(1000)
                        .collect(),
                ));
            }
            return Ok(value);
        }
        Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Для этой колонки не подключён музыкальный мост с расширенным плеером".into(),
        ))
    }

    /// Cover keys originate in bridge events. Only configured state servers
    /// receive requests, and each bridge checks its own station and key cache.
    pub(crate) async fn player_cover(&self, duid: &str, key: &str) -> Option<PlayerCover> {
        if !is_cover_key(key) {
            return None;
        }
        let mut requests = self
            .state_urls
            .iter()
            .map(|url| self.fetch_player_cover(url, duid, key))
            .collect::<futures_util::stream::FuturesUnordered<_>>();
        while let Some(result) = requests.next().await {
            if result.is_some() {
                return result;
            }
        }
        None
    }

    async fn fetch_player_cover(
        &self,
        state_url: &str,
        duid: &str,
        key: &str,
    ) -> Option<PlayerCover> {
        const MAX_BYTES: usize = 2 * 1024 * 1024;
        let base = reqwest::Url::parse(state_url).ok()?;
        let mut url = base.join(&format!("cover/{key}")).ok()?;
        url.set_query(base.query());
        url.query_pairs_mut().append_pair("duid", duid);
        let mut response = self.client.get(url).send().await.ok()?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|size| size > MAX_BYTES as u64)
        {
            return None;
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)?
            .to_str()
            .ok()?
            .split(';')
            .next()?
            .trim()
            .to_owned();
        if !matches!(
            content_type.as_str(),
            "image/jpeg" | "image/png" | "image/webp"
        ) {
            return None;
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if body.len() + chunk.len() > MAX_BYTES {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        (!body.is_empty()).then_some(PlayerCover { content_type, body })
    }

    /// Fetches all function catalogs concurrently, skipping failed servers
    pub async fn functions(&self) -> HashMap<String, FunctionDefinition> {
        let mut functions = HashMap::new();
        for url in &self.function_urls {
            match self.client.get(url).send().await {
                Ok(response) if response.status().is_success() => {
                    let Ok(catalog) = response
                        .json::<HashMap<String, RemoteFunctionCatalogEntry>>()
                        .await
                    else {
                        tracing::warn!("invalid function catalog from {url}");
                        continue;
                    };
                    for (name, entry) in catalog {
                        self.owners
                            .write()
                            .unwrap()
                            .insert(name.clone(), url.clone());
                        functions.insert(
                            name,
                            FunctionDefinition {
                                arguments_json_schema: Some(json!({
                                    "type": "object",
                                    "properties": entry.arguments,
                                })),
                                description: entry.description,
                                kind: FunctionKind::Remote {
                                    has_response: entry.has_response,
                                    directive: entry.directive,
                                },
                            },
                        );
                    }
                }
                _ => tracing::warn!("function server {url} unavailable"),
            }
        }
        functions
    }

    /// Calls a remote function; returns the response body
    pub async fn call_function(
        &self,
        url: &str,
        session_id: &str,
        metadata: &Value,
        name: &str,
        arguments: &Value,
    ) -> anyhow::Result<String> {
        let response = self
            .client
            .patch(url)
            .json(&json!({ "arguments": arguments, "metadata": metadata, "name": name, "sessionId": session_id }))
            .send()
            .await?;
        if !response.status().is_success() {
            anyhow::bail!("function server {url} answered {}", response.status());
        }
        Ok(response.text().await?)
    }

    /// Collects the per-turn state entries of all state servers (queried
    /// concurrently; on duplicate keys the first server wins, as in TS)
    pub async fn state(
        &self,
        session_id: &str,
        metadata: &Value,
    ) -> HashMap<String, (String, String)> {
        let body = &json!({ "metadata": metadata, "sessionId": session_id });
        let fetches = self.state_urls.iter().map(|url| async move {
            let fetch = async {
                let response = self.client.post(url).json(body).send().await?;
                let entries = response.json::<HashMap<String, StateEntry>>().await?;
                Ok::<_, anyhow::Error>(entries)
            };
            (url, fetch.await)
        });

        let mut state = HashMap::new();
        for (url, result) in futures_util::future::join_all(fetches).await {
            match result {
                Ok(entries) => {
                    for (key, entry) in entries {
                        let value = match entry.value {
                            // the protocol's values are strings; keep them unquoted
                            Value::String(value) => value,
                            value => value.to_string(),
                        };
                        state.entry(key).or_insert((entry.description, value));
                    }
                }
                Err(error) => tracing::warn!("state server {url} failed: {error}"),
            }
        }
        state
    }
}
