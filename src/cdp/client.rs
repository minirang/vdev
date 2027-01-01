use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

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

type OnReply = Box<dyn FnOnce(Result<Value, CdpError>) + Send>;
type OnEvent = Arc<dyn Fn(CdpEvent) + Send + Sync>;
type OnTargets = Arc<dyn Fn() + Send + Sync>;
type OnClose = Box<dyn FnOnce(String) + Send>;

/// 열려 있는 연결의 상태. 콜백은 잠금을 푼 뒤에 부른다.
#[derive(Default)]
struct Open {
    /// 응답을 기다리는 요청과 그 요청을 보낸 세션.
    pending: HashMap<u64, (Option<String>, OnReply)>,
    sessions: HashMap<String, (OnEvent, OnClose)>,
    /// 탭이 생기거나 바뀌거나 사라질 때 부른다.
    on_targets: Option<OnTargets>,
}

/// 연결이 끝나면 `None`이 된다.
struct State(Mutex<Option<Open>>);

impl State {
    fn lock(&self) -> MutexGuard<'_, Option<Open>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn receive(&self, mut message: Value) {
        if let Some(id) = message["id"].as_u64() {
            let waiting = self.lock().as_mut().and_then(|open| open.pending.remove(&id));
            if let Some((_, reply)) = waiting {
                reply(match message["error"]["message"].as_str() {
                    Some(error) => Err(CdpError::Protocol(error.into())),
                    None => Ok(message["result"].take()),
                });
            }
        } else if message["method"] == "Target.detachedFromTarget" {
            if let Some(on_close) =
                message["params"]["sessionId"].as_str().and_then(|id| self.end_session(id))
            {
                on_close("탭이 닫혔습니다".into());
            }
        } else if matches!(
            message["method"].as_str(),
            Some("Target.targetCreated" | "Target.targetInfoChanged" | "Target.targetDestroyed")
        ) {
            let on_targets = self.lock().as_ref().and_then(|open| open.on_targets.clone());
            if let Some(on_targets) = on_targets {
                on_targets();
            }
        } else if let (Some(method), Some(id)) = (message["method"].as_str(), message["sessionId"].as_str()) {
            let on_event = self.lock().as_ref().and_then(|open| Some(open.sessions.get(id)?.0.clone()));
            if let Some(on_event) = on_event {
                on_event(CdpEvent { method: method.into(), params: message["params"].take() });
            }
        }
    }

    /// 세션을 지우고 기다리던 요청을 실패로 끝낸다. 이미 끝난 세션이면 `None`.
    fn end_session(&self, id: &str) -> Option<OnClose> {
        let (on_close, waiting) = {
            let mut open = self.lock();
            let open = open.as_mut()?;
            let (_, on_close) = open.sessions.remove(id)?;
            let waiting: Vec<_> =
                open.pending.extract_if(|_, (session, _)| session.as_deref() == Some(id)).collect();
            (on_close, waiting)
        };
        for (_, (_, reply)) in waiting {
            reply(Err(CdpError::Closed));
        }
        Some(on_close)
    }

    fn close(&self) -> Vec<OnClose> {
        let Some(open) = self.lock().take() else { return Vec::new() };
        for (_, reply) in open.pending.into_values() {
            reply(Err(CdpError::Closed));
        }
        open.sessions.into_values().map(|(_, on_close)| on_close).collect()
    }
}

struct Socket {
    next_id: AtomicU64,
    state: Arc<State>,
    outgoing: mpsc::UnboundedSender<Message>,
    reader: AbortHandle,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.reader.abort();
        self.state.close();
        let _ = self.outgoing.send(Message::Close(None));
    }
}

/// 브라우저와 맺은 연결. 탭마다 세션을 열어 함께 쓴다. 복제본이 모두 사라지면 닫는다.
#[derive(Clone)]
pub struct Connection(Arc<Socket>);

impl Connection {
    pub async fn open(ws_url: &str) -> anyhow::Result<Connection> {
        // 기본 제한(프레임 16MB)을 넘는 응답 본문이 오면 연결이 끊긴다.
        let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
        let (socket, _) = connect_async_with_config(ws_url, Some(config), true).await?;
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

        let state = Arc::new(State(Mutex::new(Some(Open::default()))));
        let received = state.clone();
        let reader = tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else { continue };
                if let Some(message) = parse_message(&text) {
                    received.receive(message);
                }
            }
            for on_close in received.close() {
                on_close("브라우저 연결이 끊어졌습니다".into());
            }
        });
        let reader = reader.abort_handle();
        Ok(Connection(Arc::new(Socket { next_id: AtomicU64::new(1), state, outgoing, reader })))
    }

    pub fn is_closed(&self) -> bool {
        self.0.state.lock().is_none()
    }

    pub fn watch_targets(&self, on_targets: Arc<dyn Fn() + Send + Sync>) {
        if let Some(open) = self.0.state.lock().as_mut() {
            open.on_targets = Some(on_targets);
        }
        self.call(None, "Target.setDiscoverTargets", json!({ "discover": true }), |_| {});
    }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        let (reply, response) = oneshot::channel();
        self.call(None, method, params, move |result| {
            let _ = reply.send(result);
        });
        response.await.unwrap_or(Err(CdpError::Closed))
    }

    /// 이벤트와 응답은 받은 순서대로 전달한다. `on_close`는 상대가 세션을 끝냈을 때만 부른다.
    pub async fn attach(
        &self,
        target: &str,
        on_event: impl Fn(CdpEvent) + Send + Sync + 'static,
        on_close: impl FnOnce(String) + Send + 'static,
    ) -> Result<Client, CdpError> {
        let (reply, response) = oneshot::channel();
        let connection = self.clone();
        // 다음 이벤트를 읽기 전에 세션을 등록한다. 기다리던 쪽이 그만뒀으면 `Client`가 버려지면서 세션도 닫힌다.
        self.call(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target, "flatten": true }),
            move |result| {
                let _ = reply.send(result.map(|result| {
                    let id = result["sessionId"].as_str().unwrap_or_default().to_string();
                    if let Some(open) = connection.0.state.lock().as_mut() {
                        open.sessions.insert(id.clone(), (Arc::new(on_event), Box::new(on_close)));
                    }
                    Client(Arc::new(Session { connection, id }))
                }));
            },
        );
        response.await.unwrap_or(Err(CdpError::Closed))
    }

    fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        on_reply: impl FnOnce(Result<Value, CdpError>) + Send + 'static,
    ) {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        let mut state = self.0.state.lock();
        let open = state.as_mut().filter(|open| session.is_none_or(|s| open.sessions.contains_key(s)));
        let Some(open) = open else {
            drop(state);
            return on_reply(Err(CdpError::Closed));
        };
        open.pending.insert(id, (session.map(String::from), Box::new(on_reply)));
        drop(state);
        let mut request = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            request["sessionId"] = session.into();
        }
        let _ = self.0.outgoing.send(Message::text(request.to_string()));
    }
}

struct Session {
    connection: Connection,
    id: String,
}

impl Session {
    fn close(&self) {
        if self.connection.0.state.end_session(&self.id).is_some() {
            self.connection.call(None, "Target.detachFromTarget", json!({ "sessionId": self.id }), |_| {});
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// 탭 하나와 맺은 세션. 복제본이 모두 사라지면 닫는다.
#[derive(Clone)]
pub struct Client(Arc<Session>);

impl Client {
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
        self.0.connection.call(Some(&self.0.id), method, params, on_reply);
    }

    /// 이 탭에 딸린 세션을 등록한다. 첫 이벤트를 놓치지 않게 `Target.attachedToTarget`을 받은 자리에서 부른다.
    pub fn adopt(
        &self,
        session: &str,
        on_event: impl Fn(CdpEvent) + Send + Sync + 'static,
        on_close: impl FnOnce(String) + Send + 'static,
    ) -> Client {
        let connection = self.0.connection.clone();
        if let Some(open) = connection.0.state.lock().as_mut() {
            open.sessions.insert(session.into(), (Arc::new(on_event), Box::new(on_close)));
        }
        Client(Arc::new(Session { connection, id: session.into() }))
    }

    pub fn close(&self) {
        self.0.close();
    }
}

/// 읽을 수 없는 응답은 오류 응답으로 바꾼다. 버리면 기다리는 쪽이 영원히 멈춘다.
fn parse_message(text: &str) -> Option<Value> {
    if let Ok(message) = serde_json::from_str(text) {
        return Some(message);
    }
    if let Ok(message) = serde_json::from_str(&replace_lone_surrogates(text)) {
        return Some(message);
    }
    let id: u64 = text.strip_prefix("{\"id\":")?.split(',').next()?.parse().ok()?;
    Some(json!({ "id": id, "error": { "message": "브라우저의 응답을 해석하지 못했습니다" } }))
}

/// V8은 이모지가 반으로 잘린 문자열도 `\ud83d`처럼 보내지만 serde_json은 그런 JSON을 거부한다.
fn replace_lone_surrogates(text: &str) -> String {
    let unit = |at: usize| {
        let hex = text.get(at..at + 6)?.strip_prefix("\\u")?;
        u16::from_str_radix(hex, 16).ok()
    };
    let mut out = String::with_capacity(text.len());
    let (mut done, mut at) = (0, 0);
    while let Some(found) = text[at..].find('\\') {
        at += found;
        let length = match (unit(at), unit(at + 6)) {
            (Some(0xd800..0xdc00), Some(0xdc00..0xe000)) => 12,
            (Some(0xd800..0xe000), _) => {
                out.push_str(&text[done..at]);
                out.push_str("\\ufffd");
                done = at + 6;
                6
            }
            (Some(_), _) => 6,
            (None, _) => 2,
        };
        at = text.floor_char_boundary(at + length);
    }
    out + &text[done..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_half_emoji() {
        let parse = |s: &str| parse_message(s).unwrap()["v"].as_str().unwrap().to_string();
        assert_eq!(parse(r#"{"v":"a\ud83d"}"#), "a\u{fffd}");
        assert_eq!(
            parse(r#"{"v":"\ude00\ud83d\ude00\ud83dx\ud83d\ud83d\ude00"}"#),
            "\u{fffd}😀\u{fffd}x\u{fffd}😀"
        );
        assert_eq!(parse(r#"{"v":"\\ud83d \ud83d"}"#), "\\ud83d \u{fffd}");
        assert_eq!(parse(r#"{"v":"한\ud83d글"}"#), "한\u{fffd}글");
    }

    #[test]
    fn unreadable_replies_still_answer() {
        let deep = format!(r#"{{"id":7,"result":{}{}}}"#, "[".repeat(500), "]".repeat(500));
        let message = parse_message(&deep).unwrap();
        assert_eq!(message["id"], 7);
        assert!(message["error"]["message"].is_string());
        assert!(parse_message("garbage").is_none());
    }
}
