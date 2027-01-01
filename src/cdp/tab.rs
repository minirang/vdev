//! 탭과, 다른 프로세스에서 도는 그 탭의 iframe, 그리고 워커를 하나처럼 다룬다.
//! 그들에게서 온 id에는 세션 번호를 붙이고, 명령을 보낼 때 그 번호를 보고 받을 세션을 고른다.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::time::timeout;

use super::browser::Browser;
use super::client::{CdpError, CdpEvent, Client};

/// 탭 자신은 0이고, iframe은 1부터다.
pub type FrameNo = u64;

pub const DOMAINS: [&str; 9] =
    ["DOM", "Overlay", "Runtime", "Log", "Network", "Page", "CSS", "Performance", "Debugger"];

const WORKER_DOMAINS: [&str; 4] = ["Runtime", "Log", "Network", "Debugger"];

const SHIFT: u32 = 32;

/// 노드가 있는 세션.
pub fn frame_of_node(node: i64) -> FrameNo {
    (node >> SHIFT) as FrameNo
}

/// id에 세션 번호를 붙인다. 탭 자신의 id는 그대로 둔다.
pub fn tagged(frame: FrameNo, id: &str) -> String {
    if frame == 0 { id.into() } else { format!("f{frame}#{id}") }
}

pub fn split_tag(id: &str) -> (FrameNo, &str) {
    let tag = id.strip_prefix('f').and_then(|rest| rest.split_once('#'));
    tag.and_then(|(frame, id)| Some((frame.parse().ok()?, id))).unwrap_or((0, id))
}

fn is_node_key(key: &str) -> bool {
    matches!(key, "nodeId" | "parentId" | "parentNodeId" | "previousNodeId" | "hostId" | "rootId" | "nodeIds")
}

fn is_text_key(key: &str) -> bool {
    matches!(key, "styleSheetId" | "scriptId" | "objectId" | "callFrameId")
}

/// 네트워크의 `requestId`는 탭과 iframe의 이벤트를 이어 주므로 건드리지 않고, `Fetch`의 것에만 붙인다.
fn tag(frame: FrameNo, value: &mut Value, fetch: bool) {
    let node = |v: &mut Value| {
        if let Some(id) = v.as_i64().filter(|id| *id > 0) {
            *v = (id | (frame as i64) << SHIFT).into();
        }
    };
    match value {
        Value::Array(list) => list.iter_mut().for_each(|v| tag(frame, v, fetch)),
        Value::Object(map) => {
            for (key, v) in map {
                match v {
                    Value::Number(_) if is_node_key(key) => node(v),
                    Value::Array(list) if key == "nodeIds" => list.iter_mut().for_each(node),
                    Value::String(id) if is_text_key(key) || fetch && key == "requestId" => {
                        *id = tagged(frame, id);
                    }
                    _ => tag(frame, v, fetch),
                }
            }
        }
        _ => {}
    }
}

/// 붙인 번호를 떼고 돌려준다.
fn untag(value: &mut Value) -> FrameNo {
    let mut found = 0;
    let mut node = |v: &mut Value| {
        if let Some(id) = v.as_i64().filter(|id| frame_of_node(*id) > 0) {
            found = frame_of_node(id);
            *v = (id & ((1 << SHIFT) - 1)).into();
        }
    };
    let mut rest = Vec::new();
    match value {
        Value::Array(list) => rest.extend(list),
        Value::Object(map) => {
            for (key, v) in map {
                match v {
                    Value::Number(_) if is_node_key(key) => node(v),
                    Value::Array(list) if key == "nodeIds" => list.iter_mut().for_each(&mut node),
                    Value::String(_) if !is_text_key(key) && !matches!(&**key, "requestId" | "frameId") => {}
                    _ => rest.push(v),
                }
            }
        }
        _ => {}
    }
    for v in rest {
        let inner = match v {
            Value::String(id) => {
                let (frame, bare) = split_tag(id);
                if frame > 0 {
                    *id = bare.to_string();
                }
                frame
            }
            _ => untag(v),
        };
        found = found.max(inner);
    }
    found
}

struct Frame {
    client: Client,
    /// 부모 문서의 `<iframe>`이 가리키는 id.
    id: String,
    worker: bool,
}

#[derive(Default)]
struct State {
    last: FrameNo,
    frames: BTreeMap<FrameNo, Frame>,
    /// iframe이 보낸 요청. 본문은 그 세션만 갖고 있다.
    requests: HashMap<String, FrameNo>,
    /// 나중에 생기는 iframe에도 보낼 설정.
    kept: BTreeMap<String, (String, Value)>,
}

struct Inner {
    main: Client,
    sink: Arc<dyn Fn(CdpEvent) + Send + Sync>,
    state: Mutex<State>,
}

/// 복제본이 모두 사라지면 세션을 모두 닫는다.
#[derive(Clone)]
pub struct Tab(Arc<Inner>);

impl Tab {
    pub async fn open(
        browser: &Browser,
        target: &str,
        on_event: impl Fn(CdpEvent) + Send + Sync + 'static,
        on_close: impl FnOnce(String) + Send + 'static,
    ) -> anyhow::Result<Tab> {
        let sink: Arc<dyn Fn(CdpEvent) + Send + Sync> = Arc::new(on_event);
        let slot = Arc::new(OnceLock::<Weak<Inner>>::new());
        let (events, tab) = (sink.clone(), slot.clone());
        let receive = move |event| match tab.get().and_then(Weak::upgrade) {
            Some(inner) => Tab(inner).receive(0, event),
            None => events(event),
        };
        let main = browser.attach(target, receive, on_close).await?;
        let inner = Arc::new(Inner { main, sink, state: Mutex::default() });
        let _ = slot.set(Arc::downgrade(&inner));
        Ok(Tab(inner))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 다른 프로세스에서 도는 iframe과 워커에도 연결한다. 첫 요청과 로그를 놓치지 않게 준비될 때까지 세워 둔다.
    pub fn watch_frames(&self) {
        watch(&self.0.main);
    }

    fn receive(&self, frame: FrameNo, mut event: CdpEvent) {
        if event.method == "Target.attachedToTarget" {
            return self.adopt(&event.params);
        }
        if frame > 0 {
            match event.method.as_str() {
                "DOM.documentUpdated" => {
                    // 새 문서는 노드 번호를 처음부터 다시 쓴다. 이전 문서와 섞이지 않게 먼저 지운다.
                    self.send_document(frame, Value::Null);
                    return self.load_document(frame);
                }
                // 탭의 것만 쓴다.
                "Inspector.targetCrashed" | "Page.navigatedWithinDocument" => return,
                method if method.starts_with("Network.") => {
                    if let Some(id) = event.params["requestId"].as_str() {
                        self.state().requests.insert(id.into(), frame);
                    }
                }
                _ => {
                    tag(frame, &mut event.params, event.method.starts_with("Fetch."));
                    if let Some(params) = event.params.as_object_mut() {
                        params.insert("session".into(), frame.into());
                    }
                }
            }
        }
        (self.0.sink)(event);
    }

    fn adopt(&self, params: &Value) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let (session, id) = (text(&params["sessionId"]), text(&params["targetInfo"]["targetId"]));
        let mut state = self.state();
        state.last += 1;
        let frame = state.last;
        let worker = params["targetInfo"]["type"] != "iframe";
        let (events, closed) = (Arc::downgrade(&self.0), Arc::downgrade(&self.0));
        let client = self.0.main.adopt(
            &session,
            move |event| {
                if let Some(inner) = events.upgrade() {
                    Tab(inner).receive(frame, event);
                }
            },
            move |_| {
                if let Some(inner) = closed.upgrade() {
                    Tab(inner).forget(frame);
                }
            },
        );
        state.frames.insert(frame, Frame { client: client.clone(), id, worker });
        let kept: Vec<_> = state.kept.values().cloned().collect();
        drop(state);
        let attached = json!({ "targetInfo": params["targetInfo"], "session": frame });
        (self.0.sink)(CdpEvent { method: "Target.attached".into(), params: attached });
        for domain in if worker { &WORKER_DOMAINS[..] } else { &DOMAINS[..] } {
            client.call(&format!("{domain}.enable"), json!({}), |_| {});
        }
        for (method, params) in kept {
            client.call(&method, params, |_| {});
        }
        watch(&client);
        if !worker {
            self.load_document(frame);
        }
        client.call("Runtime.runIfWaitingForDebugger", json!({}), |_| {});
    }

    /// `root`가 없으면 문서가 사라졌다는 뜻이다.
    fn send_document(&self, frame: FrameNo, root: Value) {
        let Some(id) = self.state().frames.get(&frame).map(|f| f.id.clone()) else { return };
        let params = json!({ "frameId": id, "root": root, "session": frame });
        (self.0.sink)(CdpEvent { method: "DOM.frameDocument".into(), params });
    }

    fn load_document(&self, frame: FrameNo) {
        let Some(client) = self.client(frame) else { return };
        let tab = Arc::downgrade(&self.0);
        client.call("DOM.getDocument", json!({ "depth": 3 }), move |result| {
            let Ok(mut reply) = result else { return };
            tag(frame, &mut reply, false);
            if let Some(inner) = tab.upgrade() {
                Tab(inner).send_document(frame, reply["root"].take());
            }
        });
    }

    fn forget(&self, frame: FrameNo) {
        let Some(gone) = ({
            let mut state = self.state();
            state.requests.retain(|_, f| *f != frame);
            state.frames.remove(&frame)
        }) else {
            return;
        };
        let params = json!({ "frameId": gone.id, "session": frame });
        (self.0.sink)(CdpEvent { method: "DOM.frameGone".into(), params });
    }

    /// 문서가 있는 세션. 탭과 iframe.
    pub fn documents(&self) -> Vec<FrameNo> {
        let state = self.state();
        let frames = state.frames.iter().filter(|(_, f)| !f.worker).map(|(n, _)| *n);
        std::iter::once(0).chain(frames).collect()
    }

    /// 탭과 iframe, 워커의 세션 번호.
    pub fn frames(&self) -> Vec<FrameNo> {
        std::iter::once(0).chain(self.state().frames.keys().copied()).collect()
    }

    fn client(&self, frame: FrameNo) -> Option<Client> {
        if frame == 0 {
            Some(self.0.main.clone())
        } else {
            Some(self.state().frames.get(&frame)?.client.clone())
        }
    }

    /// 명령을 받을 세션. `params`에 붙은 번호는 떼어 낸다.
    pub fn route(&self, params: &mut Value) -> FrameNo {
        let frame = untag(params);
        let request = params["requestId"].as_str().filter(|_| frame == 0);
        request.and_then(|id| self.state().requests.get(id).copied()).unwrap_or(frame)
    }

    /// 부른 순서대로 보내고, `on_reply`는 앞뒤 이벤트와의 순서를 지켜 부른다.
    pub fn call(
        &self,
        method: &str,
        mut params: Value,
        on_reply: impl FnOnce(Result<Value, CdpError>) + Send + 'static,
    ) {
        let frame = self.route(&mut params);
        self.call_in(frame, method, params, on_reply);
    }

    pub fn call_in(
        &self,
        frame: FrameNo,
        method: &str,
        params: Value,
        on_reply: impl FnOnce(Result<Value, CdpError>) + Send + 'static,
    ) {
        let Some(client) = self.client(frame) else { return on_reply(Err(CdpError::Closed)) };
        client.call(method, params, move |mut result| {
            if let Ok(reply) = &mut result
                && frame > 0
            {
                tag(frame, reply, false);
            }
            on_reply(result);
        });
    }

    pub async fn send(&self, method: &str, mut params: Value) -> Result<Value, CdpError> {
        let frame = self.route(&mut params);
        self.send_in(frame, method, params).await
    }

    pub async fn send_in(&self, frame: FrameNo, method: &str, params: Value) -> Result<Value, CdpError> {
        let (reply, response) = tokio::sync::oneshot::channel();
        self.call_in(frame, method, params, move |result| {
            let _ = reply.send(result);
        });
        response.await.unwrap_or(Err(CdpError::Closed))
    }

    /// 탭과 모든 iframe, 워커에 보낸다. 첫 번째는 탭의 응답이다. 바쁜 워커는 오래 기다리지 않는다.
    pub async fn send_all(&self, method: &str, params: Value) -> Vec<Result<Value, CdpError>> {
        let send = async |frame| match frame {
            0 => self.send_in(0, method, params.clone()).await,
            _ => {
                let reply =
                    timeout(Duration::from_secs(1), self.send_in(frame, method, params.clone())).await;
                reply.unwrap_or(Err(CdpError::Closed))
            }
        };
        join_all(self.frames().into_iter().map(send)).await
    }

    /// 응답이 필요 없는 명령을 탭과 모든 iframe에 보낸다.
    pub fn call_all(&self, method: &str, params: Value) {
        for frame in self.frames() {
            self.call_in(frame, method, params.clone(), |_| {});
        }
    }

    /// 지금 있는 iframe과 나중에 생길 iframe에 모두 보낸다.
    pub fn set_all(&self, key: &str, method: &str, params: Value) {
        self.keep(key, Some((method, params.clone())));
        self.call_all(method, params);
    }

    /// 나중에 생기는 iframe에도 `method`를 보낸다. `None`이면 그만둔다.
    pub fn keep(&self, key: &str, command: Option<(&str, Value)>) {
        let mut state = self.state();
        match command {
            Some((method, params)) => state.kept.insert(key.into(), (method.into(), params)),
            None => state.kept.remove(key),
        };
    }

    pub fn close(&self) {
        let frames = std::mem::take(&mut self.state().frames);
        frames.values().for_each(|f| f.client.close());
        self.0.main.close();
    }
}

fn watch(client: &Client) {
    let params = json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true,
        "filter": [{ "type": "iframe" }, { "type": "worker" }, { "type": "service_worker" }] });
    client.call("Target.setAutoAttach", params, |_| {});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_survive_a_round_trip() {
        let original = json!({ "nodeId": 7, "previousNodeId": 0, "nodeIds": [1, 2], "requestId": "9.1",
            "node": { "children": [{ "nodeId": 8, "nodeValue": "f1#x" }] },
            "ranges": [{ "styleSheetId": "style-1", "scriptId": "3" }] });
        let mut value = original.clone();
        tag(3, &mut value, false);
        assert_eq!(value["previousNodeId"], 0);
        assert_eq!(frame_of_node(value["node"]["children"][0]["nodeId"].as_i64().unwrap()), 3);
        assert_eq!((&value["requestId"], &value["ranges"][0]["scriptId"]), (&json!("9.1"), &json!("f3#3")));
        assert_eq!(untag(&mut value), 3);
        assert_eq!(value, original);
        assert_eq!(untag(&mut value), 0);

        let mut paused = json!({ "requestId": "interception-job-1.0" });
        tag(2, &mut paused, true);
        assert_eq!((untag(&mut paused), &paused["requestId"]), (2, &json!("interception-job-1.0")));
    }
}
