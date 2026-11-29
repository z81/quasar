//! Authenticated HA transport. Commands use one exact, freshly validated entity.
use anyhow::{bail, ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub fn websocket_url(address: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(address).ok()?;
    let (base, suffix) = url.path().split_once("/api/mcp")?;
    if !suffix.is_empty() && !suffix.starts_with('/') {
        return None;
    }
    let path = format!("{base}/api/websocket");
    let scheme = match url.scheme() {
        "http" => "ws",
        "https" => "wss",
        _ => return None,
    };
    url.set_scheme(scheme).ok()?;
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

pub struct Registry {
    pub areas: Vec<Value>,
    pub devices: Vec<Value>,
    pub entities: Vec<Value>,
    pub states: Vec<Value>,
    pub exposed: Value,
    pub services: Value,
    pub temperature_unit: Option<String>,
}

pub async fn fetch(address: &str, token: &str) -> Result<Registry> {
    let mut socket = connect(address, token).await?;
    let registry = snapshot(&mut socket).await?;
    let _ = socket.close(None).await;
    Ok(registry)
}

async fn connect(address: &str, token: &str) -> Result<Socket> {
    let url = websocket_url(address).context("not a Home Assistant endpoint")?;
    let (mut socket, _) = connect_async(url).await?;
    ensure!(
        receive(&mut socket).await?["type"] == "auth_required",
        "authentication protocol"
    );
    socket
        .send(Message::Text(
            json!({"type":"auth", "access_token": token})
                .to_string()
                .into(),
        ))
        .await?;
    ensure!(
        receive(&mut socket).await?["type"] == "auth_ok",
        "authentication failed"
    );
    Ok(socket)
}

/// A live state_changed subscription delivers transitions only, including after reconnect.
pub(crate) struct StateEvents {
    socket: Socket,
    ping_id: u64,
}

impl StateEvents {
    pub async fn subscribe(address: &str, token: &str) -> Result<Self> {
        let mut socket = connect(address, token).await?;
        request_message(
            &mut socket,
            1,
            json!({"type":"subscribe_events","event_type":"state_changed"}),
        )
        .await?;
        Ok(Self { socket, ping_id: 1 })
    }

    pub async fn next(&mut self) -> Result<(String, String, String)> {
        use std::time::Duration;
        use tokio::time::timeout;

        loop {
            let message = match timeout(Duration::from_secs(60), receive(&mut self.socket)).await {
                Ok(message) => message?,
                Err(_) => {
                    self.ping_id += 1;
                    let ping =
                        Message::Text(json!({"id":self.ping_id,"type":"ping"}).to_string().into());
                    timeout(Duration::from_secs(10), async {
                        self.socket.send(ping).await?;
                        receive(&mut self.socket).await
                    })
                    .await??
                }
            };
            if message["type"] != "event"
                || message["id"] != 1
                || message["event"]["event_type"] != "state_changed"
            {
                continue;
            }
            let data = &message["event"]["data"];
            if let (Some(id), Some(from), Some(to)) = (
                data["entity_id"].as_str(),
                data["old_state"]["state"].as_str(),
                data["new_state"]["state"].as_str(),
            ) {
                if from != to
                    && !matches!(from, "unknown" | "unavailable")
                    && !matches!(to, "unknown" | "unavailable")
                {
                    return Ok((id.into(), from.into(), to.into()));
                }
            }
        }
    }
}

/// A state_changed event already proves this HA user can read the entity. Recheck the
/// dashboard's additional Assist exposure, entity visibility and device-disable filters.
pub(crate) async fn event_visible(address: &str, token: &str, entity_id: &str) -> Result<bool> {
    let mut socket = connect(address, token).await?;
    let exposure = request(&mut socket, 1, "homeassistant/expose_entity/list").await?;
    if exposure["exposed_entities"][entity_id]["conversation"] != true {
        return Ok(false);
    }
    let entries = request_message(
        &mut socket,
        2,
        json!({"type":"config/entity_registry/get_entries","entity_ids":[entity_id]}),
    )
    .await?;
    let entry = entries
        .get(entity_id)
        .context("missing entity lookup result")?;
    if !entry["hidden_by"].is_null() || !entry["disabled_by"].is_null() {
        return Ok(false);
    }
    if let Some(device_id) = entry["device_id"].as_str() {
        let devices = array(request(&mut socket, 3, "config/device_registry/list").await?)?;
        if devices
            .iter()
            .any(|d| d["id"] == device_id && !d["disabled_by"].is_null())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Home Assistant expands recurrence and exceptions within the requested range.
pub(crate) async fn calendar_starts(
    address: &str,
    token: &str,
    entity_id: &str,
) -> Result<Vec<chrono::DateTime<chrono::Utc>>> {
    ensure!(
        event_visible(address, token, entity_id).await?,
        "calendar is not published"
    );
    let mut socket = connect(address, token).await?;
    let now = chrono::Utc::now();
    let response = request_message(&mut socket, 1, json!({
        "type":"call_service","domain":"calendar","service":"get_events",
        "target":{"entity_id":entity_id},"return_response":true,
        "service_data":{"start_date_time":(now-chrono::Duration::days(2)).to_rfc3339(),"end_date_time":(now+chrono::Duration::days(16)).to_rfc3339()}
    })).await?;
    let events = response["response"][entity_id]["events"]
        .as_array()
        .context("calendar response missing events")?;
    let mut starts = vec![];
    for event in events {
        let start = event["start"].as_str().context("event missing start")?;
        if chrono::NaiveDate::parse_from_str(start, "%Y-%m-%d").is_ok() {
            continue;
        }
        starts.push(chrono::DateTime::parse_from_rfc3339(start)?.with_timezone(&chrono::Utc));
    }
    Ok(starts)
}

async fn snapshot(socket: &mut Socket) -> Result<Registry> {
    // Require the exposure list. Reading all states must not expand Assist's scope.
    let exposed = request(socket, 1, "homeassistant/expose_entity/list").await?;
    ensure!(
        exposed["exposed_entities"].is_object(),
        "invalid exposure list"
    );
    let areas = array(request(socket, 2, "config/area_registry/list").await?)?;
    let devices = array(request(socket, 3, "config/device_registry/list").await?)?;
    let entities = array(request(socket, 4, "config/entity_registry/list").await?)?;
    let states = array(request(socket, 5, "get_states").await?)?;
    // Missing optional capability metadata must not take the state dashboard down.
    let services = request(socket, 6, "get_services")
        .await
        .unwrap_or(Value::Null);
    let config = request(socket, 7, "get_config")
        .await
        .unwrap_or(Value::Null);
    Ok(Registry {
        areas,
        devices,
        entities,
        states,
        exposed: exposed["exposed_entities"].clone(),
        services,
        temperature_unit: config["unit_system"]["temperature"]
            .as_str()
            .map(str::to_owned),
    })
}

pub async fn execute(
    address: &str,
    token: &str,
    action: &super::controls::Action,
) -> Result<(), super::controls::ActionError> {
    use super::controls::{self, ActionError};
    let mut socket = connect(address, token)
        .await
        .map_err(|_| ActionError::Unavailable)?;
    let registry = snapshot(&mut socket)
        .await
        .map_err(|_| ActionError::Unavailable)?;
    let command = controls::prepare(&registry, action)?;
    // No retries: a lost acknowledgement must never send the physical action twice.
    let result = request_message(&mut socket, 8, command)
        .await
        .map_err(|_| ActionError::Unconfirmed);
    let _ = socket.close(None).await;
    result.map(|_| ())
}

fn array(value: Value) -> Result<Vec<Value>> {
    value
        .as_array()
        .cloned()
        .context("invalid registry response")
}

async fn request(socket: &mut Socket, id: u64, kind: &str) -> Result<Value> {
    request_message(socket, id, json!({"type": kind})).await
}

async fn request_message(socket: &mut Socket, id: u64, mut request: Value) -> Result<Value> {
    request["id"] = json!(id);
    socket
        .send(Message::Text(request.to_string().into()))
        .await?;
    loop {
        let message = receive(socket).await?;
        if message["id"].as_u64() == Some(id) {
            ensure!(message["success"] == true, "registry request rejected");
            return Ok(message["result"].clone());
        }
    }
}

async fn receive(socket: &mut Socket) -> Result<Value> {
    while let Some(message) = socket.next().await {
        match message? {
            Message::Text(text) => return Ok(serde_json::from_str(&text)?),
            Message::Ping(data) => socket.send(Message::Pong(data)).await?,
            Message::Close(_) => bail!("registry connection closed"),
            _ => {}
        }
    }
    bail!("registry connection ended")
}
