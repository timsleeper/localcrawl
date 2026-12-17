//! Minimal Chrome DevTools Protocol client over a loopback WebSocket.
//!
//! Commands are correlated by id; events are routed to per-session channels
//! (flattened target sessions).

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// A protocol event delivered to a session subscriber.
#[derive(Debug, Clone)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type Sessions = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<CdpEvent>>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A connected CDP client.
pub struct CdpClient {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    sessions: Sessions,
    next_id: AtomicU64,
    alive: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<()>>,
}

impl CdpClient {
    /// Connects to a `ws://127.0.0.1:<port>/devtools/browser/<id>` endpoint.
    pub async fn connect(ws_url: &str) -> Result<CdpClient, String> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(512 << 20))
            .max_frame_size(Some(512 << 20));
        let (ws, _) = tokio_tungstenite::connect_async_with_config(ws_url, Some(config), true)
            .await
            .map_err(|e| format!("DevTools connection failed: {e}"))?;
        let (mut sink, mut stream) = ws.split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let writer = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let reader = {
            let pending = pending.clone();
            let sessions = sessions.clone();
            let alive = alive.clone();
            tokio::spawn(async move {
                while let Some(msg) = stream.next().await {
                    let text = match msg {
                        Ok(Message::Text(t)) => t.as_str().to_string(),
                        Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).to_string(),
                        Ok(Message::Close(_)) | Err(_) => break,
                        Ok(_) => continue,
                    };
                    let Ok(v) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if let Some(id) = v.get("id").and_then(Value::as_u64) {
                        let tx = lock(&pending).remove(&id);
                        if let Some(tx) = tx {
                            let result = match v.get("error") {
                                Some(err) => Err(err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("CDP error")
                                    .to_string()),
                                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
                            };
                            let _ = tx.send(result);
                        }
                    } else if let Some(method) = v.get("method").and_then(Value::as_str) {
                        let session = v
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let tx = lock(&sessions).get(&session).cloned();
                        if let Some(tx) = tx {
                            let _ = tx.send(CdpEvent {
                                method: method.to_string(),
                                params: v.get("params").cloned().unwrap_or(Value::Null),
                            });
                        }
                    }
                }
                alive.store(false, Ordering::SeqCst);
                // Fail every outstanding command.
                for (_, tx) in lock(&pending).drain() {
                    let _ = tx.send(Err("DevTools connection closed".into()));
                }
                lock(&sessions).clear();
            })
        };

        Ok(CdpClient {
            out,
            pending,
            sessions,
            next_id: AtomicU64::new(1),
            alive,
            tasks: vec![writer, reader],
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Sends a command (optionally on a flattened session) and awaits its result.
    pub async fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        if !self.is_alive() {
            return Err("DevTools connection closed".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_string());
        }
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        if self.out.send(Message::text(msg.to_string())).is_err() {
            lock(&self.pending).remove(&id);
            return Err("DevTools connection closed".into());
        }
        match rx.await {
            Ok(r) => r.map_err(|e| format!("{method}: {e}")),
            Err(_) => Err("DevTools connection closed".into()),
        }
    }

    /// Routes events of a session to a new channel.
    pub fn subscribe(&self, session: &str) -> mpsc::UnboundedReceiver<CdpEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        lock(&self.sessions).insert(session.to_string(), tx);
        rx
    }

    pub fn unsubscribe(&self, session: &str) {
        lock(&self.sessions).remove(session);
    }
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}
