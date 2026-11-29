use super::{engine, model::StateTrigger, AutomationState};
use crate::{config::McpServerConfig, home_assistant::registry};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    time::{sleep, timeout},
};

#[derive(Clone, PartialEq)]
pub(super) struct Route {
    pub duid: String,
    pub scenario_id: String,
    pub trigger: StateTrigger,
}

struct Listener {
    config: McpServerConfig,
    rules: watch::Sender<Vec<Route>>,
    // Dropping the sender retires the subscription after an in-flight dispatch finishes.
    _lifetime: oneshot::Sender<()>,
}

#[derive(Default)]
pub(super) struct Listeners(HashMap<String, Listener>);

impl Listeners {
    pub async fn sync(
        &mut self,
        state: &Arc<AutomationState>,
        mut desired: HashMap<String, Vec<Route>>,
    ) {
        let runtime = state.api.runtime.snapshot();
        self.0.retain(|source, listener| {
            desired.contains_key(source)
                && runtime.config.mcp_servers.iter().any(|server| {
                    &server.prefix == source
                        && server.url == listener.config.url
                        && server.token == listener.config.token
                })
        });
        let mut connections = state.event_connections.lock().await;
        connections.retain(|source, _| self.0.contains_key(source));
        for server in &runtime.config.mcp_servers {
            let Some(mut routes) = desired.remove(&server.prefix) else {
                continue;
            };
            let Some(token) = server.token.as_ref().filter(|token| !token.is_empty()) else {
                continue;
            };
            if registry::websocket_url(&server.url).is_none() {
                continue;
            }
            routes.sort_by(|a, b| (&a.duid, &a.scenario_id).cmp(&(&b.duid, &b.scenario_id)));
            if let Some(listener) = self.0.get(&server.prefix) {
                if *listener.rules.borrow() != routes {
                    listener.rules.send_replace(routes);
                }
                continue;
            }
            let (rules, rx) = watch::channel(routes);
            let online = Arc::new(AtomicBool::new(false));
            connections.insert(server.prefix.clone(), online.clone());
            let (lifetime, closed) = oneshot::channel();
            tokio::spawn(listen(
                state.clone(),
                server.clone(),
                token.clone(),
                rx,
                online,
                closed,
            ));
            self.0.insert(
                server.prefix.clone(),
                Listener {
                    config: server.clone(),
                    rules,
                    _lifetime: lifetime,
                },
            );
        }
    }
}

async fn listen(
    state: Arc<AutomationState>,
    server: McpServerConfig,
    token: String,
    rules: watch::Receiver<Vec<Route>>,
    online: Arc<AtomicBool>,
    mut closed: oneshot::Receiver<()>,
) {
    let deadline = Duration::from_secs(15);
    loop {
        let subscription = tokio::select! {
            _ = &mut closed => return,
            result = timeout(deadline, registry::StateEvents::subscribe(&server.url, &token)) => result,
        };
        if let Ok(Ok(mut stream)) = subscription {
            online.store(true, Ordering::Relaxed);
            loop {
                let event = tokio::select! {
                    _ = &mut closed => return,
                    result = stream.next() => result,
                };
                let Ok((entity_id, from, to)) = event else {
                    break;
                };
                let matched: Vec<_> = rules
                    .borrow()
                    .iter()
                    .filter(|route| {
                        let e = &route.trigger;
                        e.entity_id == entity_id
                            && e.to == to
                            && (e.from.is_empty() || e.from == from)
                    })
                    .cloned()
                    .collect();
                if matched.is_empty() {
                    continue;
                }
                // Exposure may have been revoked since the scenario was saved.
                if !matches!(
                    timeout(
                        deadline,
                        registry::event_visible(&server.url, &token, &entity_id)
                    )
                    .await,
                    Ok(Ok(true))
                ) {
                    continue;
                }
                let runtime = state.api.runtime.snapshot();
                if !runtime.config.mcp_servers.iter().any(|s| {
                    s.prefix == server.prefix && s.url == server.url && s.token == server.token
                }) {
                    break;
                }
                for route in matched {
                    let cause = format!(
                        "Home Assistant · {} · {entity_id}: {from} → {to}",
                        route.trigger.source
                    );
                    engine::launch_event(&state, route, cause).await;
                }
            }
        }
        online.store(false, Ordering::Relaxed);
        tokio::select! {
            _ = &mut closed => return,
            _ = sleep(Duration::from_secs(5)) => (),
        }
    }
}
