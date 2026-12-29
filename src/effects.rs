//! `Effect`를 실제로 실행한다. 어떤 일도 호출한 쪽을 기다리게 하지 않고, 결과는 `Msg`로 돌려준다.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::prelude::{BASE64_STANDARD, Engine};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::app::console::{ConsoleEntry, entry_from_evaluate};
use crate::app::dom::NodeId;
use crate::app::edit::Edit;
use crate::app::network::to_curl;
use crate::app::panels::{
    Area, StorageItem, cookie_moved, cookie_text, parse_cookie, resources, storage_rows,
};
use crate::app::popup::Body;
use crate::app::{Destination, Effect, ExportItem, Exported, Msg, Outcome};
use crate::cdp::browser::{Browser, Target};
use crate::cdp::client::{CdpError, Client};
use crate::shell::run::{SHELL_TIMEOUT, Shell, expand};
use crate::text::origin;

pub type CopyFn = Box<dyn FnMut(String) -> Result<(), String> + Send>;

const MAX_HITS: u64 = 1000;

/// 노드는 HTML로, 나머지는 JSON으로 바꾼다. JSON에 없는 BigInt, Map, Set과 순환 참조도 다룬다.
const SERIALIZE: &str = r#"function () {
    if (this instanceof Node) return this.outerHTML ?? this.textContent;
    const path = [];
    return JSON.stringify(this, function (key, value) {
        if (typeof value === "bigint") return value + "n";
        if (value === null || typeof value !== "object") return value;
        while (path.length && path.at(-1).out !== this) path.pop();
        if (path.some(p => p.value === value)) return "[Circular]";
        const out = value instanceof Map || value instanceof Set ? [...value] : value;
        path.push({ value, out });
        return out;
    }, 2);
}"#;

/// 페이지 로딩 지표. CLS는 web-vitals처럼 1초 안에 이어진 밀림을 5초까지 묶어 가장 큰 묶음을 쓴다.
const VITALS: &str = r#"(async () => {
    const read = type => new Promise(done => {
        const found = [];
        try {
            const observer = new PerformanceObserver(list => found.push(...list.getEntries()));
            observer.observe({ type, buffered: true });
            setTimeout(() => { found.push(...observer.takeRecords()); observer.disconnect(); done(found) }, 50);
        } catch { done(found) }
    });
    const [paints, shifts] = await Promise.all([read("largest-contentful-paint"), read("layout-shift")]);
    let cls = 0, sum = 0, first = 0, last = -Infinity;
    for (const s of shifts.filter(s => !s.hadRecentInput)) {
        if (s.startTime - last > 1000 || s.startTime - first > 5000) { sum = 0; first = s.startTime }
        last = s.startTime;
        cls = Math.max(cls, sum += s.value);
    }
    const nav = performance.getEntriesByType("navigation")[0] ?? {};
    return { cls, lcp: paints.at(-1)?.startTime, ttfb: nav.responseStart, dcl: nav.domContentLoadedEventEnd,
        load: nav.loadEventEnd, fcp: performance.getEntriesByName("first-contentful-paint")[0]?.startTime };
})()"#;

/// 연결 하나가 보내는 메시지에 번호를 붙인다.
#[derive(Clone)]
struct Reporter {
    conn: u64,
    tx: UnboundedSender<Msg>,
}

impl Reporter {
    fn send(&self, outcome: Outcome) {
        let _ = self.tx.send(Msg::Done { conn: self.conn, outcome });
    }
}

/// 취소할 수 있는 작업.
struct Running {
    task: JoinHandle<()>,
    cancelled: fn(String) -> Outcome,
    /// 사용자의 JS가 페이지에서 실행 중인지.
    in_page: Arc<AtomicBool>,
}

pub struct Runner {
    browser: Browser,
    shell: Shell,
    copy: Arc<Mutex<CopyFn>>,
    reporter: Reporter,
    client: Arc<Mutex<Option<Client>>>,
    attaching: Option<JoinHandle<()>>,
    running: Option<Running>,
}

impl Runner {
    pub fn new(browser: Browser, shell: Shell, copy: CopyFn, tx: UnboundedSender<Msg>) -> Runner {
        let (watched, changes) = (browser.clone(), tx.clone());
        tokio::spawn(async move {
            watched
                .watch_tabs(move || {
                    let _ = changes.send(Msg::TabsChanged);
                })
                .await;
        });
        Runner {
            browser,
            shell,
            copy: Arc::new(Mutex::new(copy)),
            reporter: Reporter { conn: 0, tx },
            client: Arc::default(),
            attaching: None,
            running: None,
        }
    }

    pub fn run(&mut self, effect: Effect) {
        let reporter = self.reporter.clone();
        match effect {
            Effect::Attach { target, conn } => self.attach(target, conn),
            Effect::LoadDocument => {
                self.call("DOM.getDocument", json!({ "depth": 3 }), move |result| {
                    reporter.send(Outcome::Document(result.map_err(|e| e.to_string())));
                });
            }
            Effect::RequestChildren(node) => {
                self.call("DOM.requestChildNodes", json!({ "nodeId": node, "depth": 1 }), move |result| {
                    if let Err(error) = result {
                        reporter.send(Outcome::Failed(error.to_string()));
                    }
                });
            }
            Effect::RefreshAttributes(nodes) => {
                for node in nodes {
                    let reporter = reporter.clone();
                    self.call("DOM.getAttributes", json!({ "nodeId": node }), move |result| {
                        if let Ok(mut result) = result {
                            reporter.send(Outcome::Attributes(vec![(node, result["attributes"].take())]));
                        }
                    });
                }
            }
            // 화면에 그려지지 않는 요소는 하이라이트할 수 없지만 오류로 알릴 일은 아니다.
            Effect::Highlight(node) => self.call("Overlay.highlightNode", highlight(node), |_| {}),
            Effect::HideHighlight => self.call("Overlay.hideHighlight", json!({}), |_| {}),
            Effect::SearchDom(query) => {
                let client = self.client();
                tokio::spawn(async move {
                    let result = search(client, &query).await.map_err(|e| e.to_string());
                    reporter.send(Outcome::Hits { query, result });
                });
            }
            Effect::LoadStyles(node) => {
                let client = self.client();
                tokio::spawn(async move {
                    let ask = async |method| ask(&client, method, json!({ "nodeId": node })).await;
                    let (matched, box_model) =
                        tokio::join!(ask("CSS.getMatchedStylesForNode"), ask("DOM.getBoxModel"));
                    reporter.send(Outcome::Styles { node, matched, box_model });
                });
            }
            Effect::LoadSources => {
                self.call("Page.getResourceTree", json!({}), move |result| {
                    reporter.send(Outcome::Sources(result.map(|r| resources(&r)).map_err(|e| e.to_string())));
                });
            }
            Effect::LoadStorage { origin } => {
                let client = self.client();
                tokio::spawn(async move { reporter.send(load_storage(&client, &origin).await) });
            }
            Effect::DeleteStorage { origin, item } => {
                let client = self.client();
                tokio::spawn(async move {
                    let (method, params) = match item.scope {
                        Some((domain, path)) => (
                            "Network.deleteCookies",
                            json!({ "name": item.key, "domain": domain, "path": path }),
                        ),
                        None => {
                            let id = storage_id(&origin, item.area);
                            ("DOMStorage.removeDOMStorageItem", json!({ "storageId": id, "key": item.key }))
                        }
                    };
                    if let Err(error) = send(&client, method, params).await {
                        reporter.send(Outcome::Failed(format!("지우지 못했습니다: {error}")));
                    }
                    reporter.send(load_storage(&client, &origin).await);
                });
            }
            Effect::SetStorage { origin, item } => {
                let client = self.client();
                tokio::spawn(async move {
                    let id = storage_id(&origin, item.area);
                    let params = json!({ "storageId": id, "key": item.key, "value": item.value });
                    if let Err(error) = send(&client, "DOMStorage.setDOMStorageItem", params).await {
                        reporter.send(Outcome::Failed(format!("고치지 못했습니다: {error}")));
                    }
                    reporter.send(load_storage(&client, &origin).await);
                });
            }
            Effect::LoadCookie(item) => {
                let client = self.client();
                tokio::spawn(
                    async move { reporter.send(Outcome::Cookie(find_cookie(&client, &item).await)) },
                );
            }
            Effect::SetCookie { page, old, original, text } => {
                let client = self.client();
                tokio::spawn(async move {
                    match set_cookie(&client, &page, &old, &original, &text).await {
                        Ok(name) => reporter.send(Outcome::Done(format!("쿠키를 저장했습니다: {name}"))),
                        Err(error) => reporter.send(Outcome::Failed(format!("저장하지 못했습니다: {error}"))),
                    }
                    reporter.send(load_storage(&client, origin(&page)).await);
                });
            }
            Effect::LoadHtml(node) => {
                self.call("DOM.getOuterHTML", json!({ "nodeId": node }), move |result| {
                    let html = |r: Value| r["outerHTML"].as_str().unwrap_or_default().to_string();
                    reporter
                        .send(Outcome::Html { node, result: result.map(html).map_err(|e| e.to_string()) });
                });
            }
            Effect::Edit(edit) => {
                let client = self.client();
                tokio::spawn(async move {
                    let result = apply(&client, &edit).await.map_err(|e| e.to_string());
                    reporter.send(Outcome::Edited { edit, result });
                });
            }
            Effect::LoadMetrics => {
                let client = self.client();
                tokio::spawn(async move {
                    let params = json!({ "expression": VITALS, "awaitPromise": true, "returnByValue": true, "silent": true });
                    let (metrics, mut vitals) = tokio::join!(
                        ask(&client, "Performance.getMetrics", json!({})),
                        ask(&client, "Runtime.evaluate", params)
                    );
                    reporter.send(Outcome::Metrics { metrics, vitals: vitals["result"]["value"].take() });
                });
            }
            Effect::Reload { hard } => {
                self.call("Page.reload", json!({ "ignoreCache": hard }), move |result| {
                    if let Err(error) = result {
                        reporter.send(Outcome::Failed(error.to_string()));
                    }
                });
            }
            Effect::Navigate(url) => {
                self.call("Page.navigate", json!({ "url": url }), move |result| {
                    let problem = match &result {
                        Ok(reply) => reply["errorText"].as_str().map(String::from),
                        Err(error) => Some(error.to_string()),
                    };
                    if let Some(problem) = problem {
                        reporter.send(Outcome::Failed(format!("열지 못했습니다: {problem}")));
                    }
                });
            }
            Effect::Eval(source) => {
                let (client, shell) = (self.client(), self.shell.clone());
                let in_page = Arc::new(AtomicBool::new(false));
                let started = in_page.clone();
                let task = tokio::spawn(async move {
                    reporter.send(Outcome::Evaluated(evaluate(client, &shell, &source, &started).await));
                });
                self.running =
                    Some(Running { task, cancelled: |reason| Outcome::Evaluated(Err(reason)), in_page });
            }
            Effect::Cancel => self.cancel(),
            Effect::FetchBody { serial, id } => {
                self.call("Network.getResponseBody", json!({ "requestId": id }), move |result| {
                    let result = result.map_err(|e| e.to_string()).and_then(|r| decode_body(&r, "body"));
                    reporter.send(Outcome::Body { serial, result });
                });
            }
            Effect::Export { item, to: Destination::Pipe(command) } => {
                let (client, shell) = (self.client(), self.shell.clone());
                let task = tokio::spawn(async move {
                    let result = async {
                        let input = resolve(client, &shell, item).await?;
                        shell.run(&command, Some(input), SHELL_TIMEOUT).await.map_err(|e| e.to_string())
                    };
                    reporter.send(Outcome::Piped(result.await));
                });
                self.running = Some(Running {
                    task,
                    cancelled: |reason| Outcome::Piped(Err(reason)),
                    in_page: Arc::default(),
                });
            }
            Effect::Export { item, to } => {
                let (client, shell, copy) = (self.client(), self.shell.clone(), self.copy.clone());
                tokio::spawn(async move {
                    let result = async {
                        let curl = matches!(item, ExportItem::Curl(_)) && to == Destination::Clipboard;
                        let done = match (resolve(client, &shell, item.clone()).await, item) {
                            // 화면에 보여 줄 때만 줄여 쓴 내용으로 대신한다. 저장하거나 복사하면 완전한 데이터로 오해한다.
                            (Err(_), ExportItem::RemoteJson { fallback, .. }) if to == Destination::Popup => {
                                Exported::Output(fallback)
                            }
                            (content, _) => deliver(content?, to, &copy)?,
                        };
                        Ok(if curl { Exported::CopiedCurl { shell: shell.kind.name() } } else { done })
                    };
                    reporter.send(Outcome::Exported(result.await));
                });
            }
            Effect::RefreshTabs => {
                let browser = self.browser.clone();
                tokio::spawn(async move {
                    match browser.tabs().await {
                        Ok(tabs) => reporter.send(Outcome::TabsRefreshed(tabs)),
                        Err(error) => reporter.send(Outcome::Tabs(Err(format!("{error:#}")))),
                    }
                });
            }
            Effect::Refresh(item) => {
                let (client, shell) = (self.client(), self.shell.clone());
                tokio::spawn(async move {
                    let content = resolve(client, &shell, item.clone()).await;
                    let result = content.map(|c| String::from_utf8_lossy(&c).into_owned());
                    reporter.send(Outcome::Refreshed { item, result });
                });
            }
            Effect::Restore { root, selector } => {
                self.call(
                    "DOM.querySelector",
                    json!({ "nodeId": root, "selector": selector }),
                    move |result| {
                        let node = result.ok().and_then(|r| r["nodeId"].as_i64()).filter(|n| *n > 0);
                        reporter.send(Outcome::Restored(node));
                    },
                );
            }
            Effect::ListTabs => {
                let browser = self.browser.clone();
                tokio::spawn(async move {
                    reporter.send(Outcome::Tabs(browser.tabs().await.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::Quit => {}
        }
    }

    fn client(&self) -> Option<Client> {
        lock(&self.client).clone()
    }

    fn call(
        &self,
        method: &str,
        params: Value,
        on_reply: impl FnOnce(Result<Value, CdpError>) + Send + 'static,
    ) {
        match self.client() {
            Some(client) => client.call(method, params, on_reply),
            None => on_reply(Err(CdpError::Closed)),
        }
    }

    fn attach(&mut self, target: Target, conn: u64) {
        if let Some(task) = self.attaching.take() {
            task.abort();
        }
        if let Some(old) = lock(&self.client).take() {
            old.close();
        }
        self.reporter.conn = conn;
        let (browser, reporter, slot) = (self.browser.clone(), self.reporter.clone(), self.client.clone());
        self.attaching = Some(tokio::spawn(async move {
            let result = connect(&browser, &target, &reporter).await;
            reporter.send(match result {
                Ok(client) => {
                    *lock(&slot) = Some(client);
                    Outcome::Attached(target)
                }
                Err(error) => Outcome::AttachFailed(format!("{error:#}")),
            });
        }));
    }

    fn cancel(&mut self) {
        let Some(running) = self.running.take().filter(|r| !r.task.is_finished()) else { return };
        running.task.abort();
        self.reporter.send((running.cancelled)("취소했습니다".into()));
        if let Some(client) = self.client().filter(|_| running.in_page.load(Ordering::SeqCst)) {
            tokio::spawn(async move {
                // terminateExecution은 실행 중인 JS가 없으면 다음에 실행될 페이지 코드를 죽인다.
                // 그래서 페이지가 응답하지 않을 때만 보낸다.
                let probe = client.send("Runtime.evaluate", json!({ "expression": "0" }));
                if timeout(Duration::from_millis(300), probe).await.is_err() {
                    let _ = client.send("Runtime.terminateExecution", json!({})).await;
                }
            });
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

async fn connect(browser: &Browser, target: &Target, reporter: &Reporter) -> anyhow::Result<Client> {
    let Reporter { conn, tx } = reporter.clone();
    let closed = tx.clone();
    let on_event = move |event| {
        let _ = tx.send(Msg::Cdp { conn, event });
    };
    let on_close = move |reason| {
        let _ = closed.send(Msg::Closed { conn, reason });
    };
    let client = browser.attach(&target.id, on_event, on_close).await?;
    // 재시작한 뒤 아직 불러오지 않은 탭은 답하지 않는다. 새로고침하면 바쁜 탭의 내용이 사라지므로 띄우기만 한다.
    if timeout(Duration::from_secs(1), client.send("DOM.enable", json!({}))).await.is_err() {
        browser.show(&target.id).await;
    }
    for domain in ["DOM", "Overlay", "Runtime", "Log", "Network", "Page", "CSS", "Performance"] {
        let method = format!("{domain}.enable");
        let result = timeout(Duration::from_secs(10), client.send(&method, json!({}))).await;
        result
            .map_err(|_| anyhow::anyhow!("탭이 응답하지 않습니다. 브라우저에서 이 탭을 확인하세요"))?
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok(client)
}

/// Chrome DevTools와 같은 색.
fn highlight(node: NodeId) -> Value {
    let color = |r: u8, g: u8, b: u8| json!({ "r": r, "g": g, "b": b, "a": 0.6 });
    json!({ "nodeId": node, "highlightConfig": {
        "showInfo": true,
        "contentColor": color(111, 168, 220),
        "paddingColor": color(147, 196, 125),
        "borderColor": color(255, 229, 153),
        "marginColor": color(246, 178, 107),
    }})
}

async fn search(client: Option<Client>, query: &str) -> Result<Vec<NodeId>, CdpError> {
    let client = client.ok_or(CdpError::Closed)?;
    // 검색 중에 문서를 다시 받으면 Chrome이 검색 결과를 버린다.
    let mut result = search_once(&client, query).await;
    for _ in 0..3 {
        if !matches!(result, Err(CdpError::Protocol(_))) {
            break;
        }
        result = search_once(&client, query).await;
    }
    result
}

async fn search_once(client: &Client, query: &str) -> Result<Vec<NodeId>, CdpError> {
    let found = client.send("DOM.performSearch", json!({ "query": query })).await?;
    let (id, count) = (&found["searchId"], found["resultCount"].as_u64().unwrap_or(0).min(MAX_HITS));
    let mut nodes = Vec::new();
    if count > 0 {
        let range = json!({ "searchId": id, "fromIndex": 0, "toIndex": count });
        let results = client.send("DOM.getSearchResults", range).await?;
        nodes = results["nodeIds"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
    }
    let _ = client.send("DOM.discardSearchResults", json!({ "searchId": id })).await;
    Ok(nodes)
}

async fn evaluate(
    client: Option<Client>,
    shell: &Shell,
    source: &str,
    in_page: &AtomicBool,
) -> Result<ConsoleEntry, String> {
    let client = client.ok_or_else(|| CdpError::Closed.to_string())?;
    let mut expression = expand(shell, source, SHELL_TIMEOUT).await?;
    // `{a: 1}`을 블록이 아니라 객체로 읽는다.
    if expression.trim_start().starts_with('{') && expression.trim_end().ends_with('}') {
        let wrapped = format!("({expression}\n)");
        let check = json!({ "expression": wrapped, "sourceURL": "", "persistScript": false });
        if client.send("Runtime.compileScript", check).await.is_ok_and(|r| r["exceptionDetails"].is_null()) {
            expression = wrapped;
        }
    }
    let params = json!({ "expression": expression, "replMode": true, "generatePreview": true,
        "userGesture": true, "includeCommandLineAPI": true });
    in_page.store(true, Ordering::SeqCst);
    let response = client.send("Runtime.evaluate", params).await.map_err(|e| e.to_string())?;
    Ok(entry_from_evaluate(&response))
}

async fn send(client: &Option<Client>, method: &str, params: Value) -> Result<Value, CdpError> {
    client.as_ref().ok_or(CdpError::Closed)?.send(method, params).await
}

/// 페이지를 고친다. 수정마다 표시를 남겨 하나씩 되돌릴 수 있게 한다.
async fn apply(client: &Option<Client>, edit: &Edit) -> Result<(), CdpError> {
    let (method, params) = match edit {
        Edit::Selector { sheet, range, selector } => {
            ("CSS.setRuleSelector", json!({ "styleSheetId": sheet, "range": range, "selector": selector }))
        }
        Edit::Rule { .. } => ("", Value::Null),
        Edit::Undo => ("DOM.undo", json!({})),
        Edit::Redo => ("DOM.redo", json!({})),
        Edit::Remove(node) => ("DOM.removeNode", json!({ "nodeId": node })),
        Edit::Html { node, html } => ("DOM.setOuterHTML", json!({ "nodeId": node, "outerHTML": html })),
        Edit::Style { sheet, range, text } => (
            "CSS.setStyleTexts",
            json!({ "edits": [{ "styleSheetId": sheet, "range": range, "text": text }] }),
        ),
    };
    if !matches!(edit, Edit::Undo | Edit::Redo) {
        send(client, "DOM.markUndoableState", json!({})).await?;
    }
    if let Edit::Rule { frame, selector } = edit {
        return add_rule(client, frame, selector).await;
    }
    send(client, method, params).await.map(|_| ())
}

/// DevTools처럼 페이지의 파일은 두고, 따로 만든 스타일시트 끝에 넣는다.
async fn add_rule(client: &Option<Client>, frame: &str, selector: &str) -> Result<(), CdpError> {
    let sheet =
        send(client, "CSS.createStyleSheet", json!({ "frameId": frame })).await?["styleSheetId"].take();
    let text = send(client, "CSS.getStyleSheetText", json!({ "styleSheetId": sheet })).await?;
    let text = text["text"].as_str().unwrap_or_default();
    let (line, column) = (text.matches('\n').count(), text.rsplit('\n').next().unwrap_or(text));
    let column = column.encode_utf16().count();
    let location = json!({ "startLine": line, "startColumn": column, "endLine": line, "endColumn": column });
    let rule = json!({ "styleSheetId": sheet, "ruleText": format!("{selector} {{}}"), "location": location });
    send(client, "CSS.addRule", rule).await.map(|_| ())
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

async fn find_cookie(client: &Option<Client>, item: &StorageItem) -> Result<(Value, String), String> {
    let mut reply = send(client, "Network.getCookies", json!({})).await.map_err(|e| e.to_string())?;
    let same = |c: &&mut Value| {
        let scope = item.scope.as_ref().is_some_and(|(d, p)| c["domain"] == **d && c["path"] == **p);
        c["name"] == *item.key && scope
    };
    let found = reply["cookies"].as_array_mut().and_then(|all| all.iter_mut().find(same)).map(Value::take);
    let cookie = found.ok_or("그 사이에 쿠키가 사라졌습니다")?;
    let text = cookie_text(&cookie, now());
    Ok((cookie, text))
}

/// 저장한 쿠키의 이름을 돌려준다.
async fn set_cookie(
    client: &Option<Client>,
    page: &str,
    old: &Value,
    original: &str,
    text: &str,
) -> Result<String, String> {
    let cookie = parse_cookie(text, original, old, page, now())?;
    let reply = send(client, "Network.setCookie", cookie.clone()).await.map_err(|e| e.to_string())?;
    if reply["success"] == false {
        return Err("브라우저가 이 쿠키를 받지 않았습니다. 도메인과 Secure, SameSite를 확인하세요".into());
    }
    if cookie_moved(old, &cookie) {
        let mut gone = json!({ "name": old["name"], "domain": old["domain"], "path": old["path"] });
        if !old["partitionKey"].is_null() {
            gone["partitionKey"] = old["partitionKey"].clone();
        }
        send(client, "Network.deleteCookies", gone).await.map_err(|e| e.to_string())?;
    }
    Ok(cookie["name"].as_str().unwrap_or_default().into())
}

/// 패널을 채우는 요청. 실패하거나 페이지가 바빠서 늦으면 빈 값으로 둔다.
async fn ask(client: &Option<Client>, method: &str, params: Value) -> Value {
    let Some(client) = client else { return Value::Null };
    timeout(Duration::from_secs(5), client.send(method, params))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

fn storage_id(origin: &str, area: Area) -> Value {
    json!({ "securityOrigin": origin, "isLocalStorage": area == Area::Local })
}

async fn load_storage(client: &Option<Client>, origin: &str) -> Outcome {
    let items = async |area| {
        ask(client, "DOMStorage.getDOMStorageItems", json!({ "storageId": storage_id(origin, area) })).await
    };
    let (local, session, cookies) =
        tokio::join!(items(Area::Local), items(Area::Session), ask(client, "Network.getCookies", json!({})));
    Outcome::Storage(storage_rows(&local, &session, &cookies))
}

fn decode_body(response: &Value, field: &str) -> Result<Body, String> {
    let body = response[field].as_str().unwrap_or_default();
    let bytes = match response["base64Encoded"] == true {
        true => BASE64_STANDARD.decode(body).map_err(|e| e.to_string())?,
        false => body.into(),
    };
    Ok(Body { bytes })
}

/// 내보낼 항목의 내용을 가져온다.
async fn resolve(client: Option<Client>, shell: &Shell, item: ExportItem) -> Result<Vec<u8>, String> {
    let connection = client.clone();
    let call = |method: &'static str, params: Value| async move {
        let client = connection.ok_or(CdpError::Closed);
        match client {
            Ok(client) => client.send(method, params).await,
            Err(error) => Err(error),
        }
        .map_err(|e| e.to_string())
    };
    match item {
        ExportItem::Text(text) => Ok(text.into()),
        ExportItem::OuterHtml(node) => {
            let result = call("DOM.getOuterHTML", json!({ "nodeId": node })).await?;
            Ok(result["outerHTML"].as_str().unwrap_or_default().into())
        }
        ExportItem::RemoteJson { object_id, .. } => {
            let params =
                json!({ "objectId": object_id, "functionDeclaration": SERIALIZE, "returnByValue": true });
            let result = call("Runtime.callFunctionOn", params).await;
            let result =
                result.map_err(|_| "객체가 더 이상 페이지에 없어서 전체 내용을 가져올 수 없습니다")?;
            let json = result["result"]["value"].as_str().filter(|_| result["exceptionDetails"].is_null());
            Ok(json.ok_or("이 객체는 JSON으로 바꿀 수 없습니다")?.into())
        }
        ExportItem::Body(id) => {
            let result = call("Network.getResponseBody", json!({ "requestId": id })).await;
            let result = result.map_err(|e| format!("본문을 가져오지 못했습니다: {e}"))?;
            Ok(decode_body(&result, "body")?.bytes)
        }
        ExportItem::Resource { resource, sheet, request } => {
            // 원본 대신 지금 페이지에 적용된 내용을 보여 준다.
            if let Some(id) = sheet
                && let Ok(result) = call.clone()("CSS.getStyleSheetText", json!({ "styleSheetId": id })).await
                && let Some(text) = result["text"].as_str()
            {
                return Ok(text.into());
            }
            let params = json!({ "frameId": resource.frame, "url": resource.url });
            let mut content = ask(&client, "Page.getResourceContent", params).await;
            if content.is_null()
                && let Some(id) = request
            {
                content = ask(&client, "Network.getResponseBody", json!({ "requestId": id })).await;
                content["content"] = content["body"].take();
            }
            if !content["content"].is_string() {
                return Err("Chrome이 이 파일을 갖고 있지 않습니다. r로 새로고침한 뒤 다시 여세요".into());
            }
            Ok(decode_body(&content, "content")?.bytes)
        }
        ExportItem::Curl(mut request) => {
            if request.has_post_data && request.post_data.is_none() {
                let result = call("Network.getRequestPostData", json!({ "requestId": request.id })).await;
                let result = result.map_err(|e| format!("요청 본문을 가져오지 못했습니다: {e}"))?;
                request.post_data = result["postData"].as_str().map(String::from);
            }
            Ok(to_curl(&request, shell.kind)?.into())
        }
    }
}

fn deliver(content: Vec<u8>, to: Destination, copy: &Mutex<CopyFn>) -> Result<Exported, String> {
    match to {
        Destination::Clipboard => {
            let body = Body { bytes: content };
            let Some(text) = body.text() else {
                let size = body.bytes.len();
                return Err(format!("바이너리 {size}바이트라서 복사할 수 없습니다. :w 파일로 저장하세요"));
            };
            lock(copy)(text.into())?;
            Ok(Exported::Copied { chars: text.chars().count() })
        }
        Destination::File { path, force } => {
            let path = expand_home(path);
            write_file(&path, &content, force)?;
            Ok(Exported::Wrote { path, bytes: content.len() })
        }
        Destination::Popup | Destination::Pipe(_) => {
            Ok(Exported::Output(String::from_utf8_lossy(&content).into_owned()))
        }
    }
}

fn write_file(path: &Path, content: &[u8], force: bool) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(!force).create(force).truncate(force);
    let result = options.open(path).and_then(|mut file| file.write_all(content));
    result.map_err(|error| match error.kind() {
        std::io::ErrorKind::AlreadyExists => {
            format!("이미 있는 파일입니다. 덮어쓰려면 :w! {}", path.display())
        }
        _ => format!("{}에 쓰지 못했습니다: {error}", path.display()),
    })
}

fn expand_home(path: PathBuf) -> PathBuf {
    match (path.strip_prefix("~"), std::env::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path,
    }
}

/// 시스템 클립보드. Linux에서는 주인이 사라지면 내용도 사라지므로 한 번 만든 것을 계속 쓴다.
pub fn system_clipboard() -> CopyFn {
    let mut clipboard = None;
    Box::new(move |text| {
        let set = |clipboard: &mut Option<arboard::Clipboard>| {
            let clipboard = match clipboard {
                Some(clipboard) => clipboard,
                None => clipboard.insert(arboard::Clipboard::new()?),
            };
            clipboard.set_text(text)
        };
        set(&mut clipboard).map_err(|error| format!("클립보드에 복사하지 못했습니다: {error}"))
    })
}
