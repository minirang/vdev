use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::Context;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio_tungstenite::connect_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

#[derive(Clone, Debug)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
}

#[derive(Clone, Debug)]
pub enum CdpError {
    Protocol(String),
    Closed,
}

impl fmt::Display for CdpError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Protocol(message) => f.write_str(message),
            Self::Closed => f.write_str("브라우저 연결이 끊어졌습니다"),
        }
    }
}

type Reply = Box<dyn FnOnce(Result<Value, CdpError>) + Send>;

/// 응답을 기다리는 요청. 연결이 끝나면 `None`이 된다.
#[derive(Default)]
struct Pending(Mutex<Option<HashMap<u64, Reply>>>);

impl Pending {
    fn lock(&self) -> MutexGuard<'_, Option<HashMap<u64, Reply>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn close(&self) {
        let waiting = self.lock().take();
        for (_, reply) in waiting.into_iter().flatten() {
            reply(Err(CdpError::Closed));
        }
    }
}

struct Connection {
    next_id: AtomicU64,
    pending: Arc<Pending>,
    outgoing: mpsc::UnboundedSender<Message>,
    reader: AbortHandle,
}

impl Connection {
    fn close(&self) {
        self.reader.abort();
        self.pending.close();
        let _ = self.outgoing.send(Message::Close(None));
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close();
    }
}

/// 복제본이 모두 사라지면 연결을 닫는다.
#[derive(Clone)]
pub struct Client(Arc<Connection>);

impl Client {
    /// 이벤트와 응답은 받은 순서대로 전달한다. `on_close`는 상대가 연결을 끊었을 때만 부른다.
    pub async fn connect(
        ws_url: &str,
        on_event: impl Fn(CdpEvent) + Send + 'static,
        on_close: impl FnOnce(String) + Send + 'static,
    ) -> anyhow::Result<Client> {
        // 기본 제한(프레임 16MB)을 넘는 응답 본문이 오면 연결이 끊긴다.
        let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let connecting = connect_async_with_config(ws_url, Some(config), true);
        let (socket, _) = tokio::time::timeout(Duration::from_secs(5), connecting)
            .await
            .context("탭이 응답하지 않습니다")?
            .context("탭에 연결하지 못했습니다")?;
        let (mut sink, mut stream) = socket.split();

        let (outgoing, mut queue) = mpsc::unbounded_channel::<Message>();
        tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let pending = Arc::new(Pending(Mutex::new(Some(HashMap::new()))));
        let waiting = pending.clone();
        let reader = tokio::spawn(async move {
            let mut reason = "브라우저 연결이 끊어졌습니다";
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else { continue };
                let Ok(mut message) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(id) = message["id"].as_u64() {
                    let reply = waiting.lock().as_mut().and_then(|p| p.remove(&id));
                    if let Some(reply) = reply {
                        reply(match message["error"]["message"].as_str() {
                            Some(error) => Err(CdpError::Protocol(error.into())),
                            None => Ok(message["result"].take()),
                        });
                    }
                } else if let Some(method) = message["method"].as_str().map(String::from) {
                    if method == "Inspector.detached" {
                        reason = "탭이 닫혔습니다";
                    }
                    on_event(CdpEvent { method, params: message["params"].take() });
                }
            }
            waiting.close();
            on_close(reason.into());
        });

        let connection =
            Connection { next_id: AtomicU64::new(1), pending, outgoing, reader: reader.abort_handle() };
        Ok(Client(Arc::new(connection)))
    }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        let (reply, response) = oneshot::channel();
        self.call(method, params, move |result| {
            let _ = reply.send(result);
        });
        response.await.unwrap_or(Err(CdpError::Closed))
    }

    /// 부른 순서대로 보내고, `on_reply`는 앞뒤 이벤트와의 순서를 지켜 부른다.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        on_reply: impl FnOnce(Result<Value, CdpError>) + Send + 'static,
    ) {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let rejected = match self.0.pending.lock().as_mut() {
            Some(pending) => {
                pending.insert(id, Box::new(on_reply));
                None
            }
            None => Some(on_reply),
        };
        match rejected {
            Some(on_reply) => on_reply(Err(CdpError::Closed)),
            None => {
                let request = json!({ "id": id, "method": method, "params": params }).to_string();
                let _ = self.0.outgoing.send(Message::text(request));
            }
        }
    }

    pub fn close(&self) {
        self.0.close();
    }
}
