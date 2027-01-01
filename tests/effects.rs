mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Route, TestChrome, serve};
use futures_util::{SinkExt, StreamExt};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::{Semaphore, SemaphorePermit};
use vdev::app::Mode;
use vdev::app::console::Level;
use vdev::app::network::to_curl;
use vdev::app::panels::StorageRow;
use vdev::app::popup::Popup;
use vdev::app::styles::StyleKind;
use vdev::app::{App, Destination, Effect, ExportItem, Msg};
use vdev::cdp::browser::Target;
use vdev::effects::{Runner, system_clipboard};
use vdev::shell::run::Shell;

const WAIT: Duration = Duration::from_secs(20);

/// 한꺼번에 여는 탭 수. 너무 많으면 Chrome이 느려져 시간 제한에 걸린다.
static TABS: Semaphore = Semaphore::const_new(5);

/// 화면만 없는 vdev. 클립보드는 가짜라서 사용자의 클립보드를 건드리지 않는다.
struct Session {
    app: App,
    runner: Runner,
    messages: UnboundedReceiver<Msg>,
    copied: Arc<Mutex<Vec<String>>>,
    chrome: Arc<TestChrome>,
    _permit: SemaphorePermit<'static>,
}

impl Session {
    async fn open(html: &str) -> Session {
        Session::serve(html, vec![]).await.0
    }

    async fn serve(html: &str, routes: Vec<Route>) -> (Session, u16) {
        Session::serve_in(TestChrome::shared(), html, routes).await
    }

    async fn serve_in(chrome: Arc<TestChrome>, html: &str, mut routes: Vec<Route>) -> (Session, u16) {
        routes.push(("/", "text/html; charset=utf-8", html.into()));
        let port = serve(routes).await;
        let permit = TABS.acquire().await.unwrap();
        let browser = chrome.browser().await;
        let target = browser.new_tab("about:blank").await.unwrap();
        let (tx, messages) = unbounded_channel();
        let copied = Arc::new(Mutex::new(Vec::new()));
        let sink = copied.clone();
        let copy = Box::new(move |text| {
            sink.lock().unwrap().push(text);
            Ok(())
        });
        let runner = Runner::new(browser, Shell::detect(None).unwrap(), copy, tx);
        let mut session = Session { app: App::new(), runner, messages, copied, chrome, _permit: permit };
        session.attach(target).await;
        // 연결한 뒤에 열어야 첫 요청부터 기록된다.
        session.js(&format!("location.href = 'http://127.0.0.1:{port}/'; 0")).await.unwrap();
        session.js_until("document.readyState + location.port", &format!("complete{port}")).await;
        session.until("document", |app| !app.dom.rows().is_empty()).await;
        session.keys("1");
        (session, port)
    }

    async fn attach(&mut self, target: Target) {
        let effects = self.app.attach(target);
        effects.into_iter().for_each(|e| self.runner.run(e));
        self.until("attach", |app| app.target.is_some() && !app.dom.rows().is_empty()).await;
    }

    fn update(&mut self, msg: Msg) {
        self.app.update(msg).into_iter().for_each(|e| self.runner.run(e));
    }

    fn keys(&mut self, input: &str) {
        let mut rest = input;
        while let Some(c) = rest.chars().next() {
            let special = [
                ("<CR>", KeyEvent::from(KeyCode::Enter)),
                ("<Esc>", KeyEvent::from(KeyCode::Esc)),
                ("<C-c>", KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
                ("<C-a>", KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
                ("<C-e>", KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
                ("<C-r>", KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
                ("<C-s>", KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
                ("<C-u>", KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            ];
            let found = special.into_iter().find(|(name, _)| rest.starts_with(name));
            let (length, key) = found
                .map_or((c.len_utf8(), KeyEvent::from(KeyCode::Char(c))), |(name, key)| (name.len(), key));
            rest = &rest[length..];
            self.update(Msg::Key { key, burst: false });
        }
    }

    async fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + WAIT;
        let mut seen = Vec::new();
        while !done(&self.app) {
            // 메시지가 끝없이 이어져도 제때 끝낸다.
            if Instant::now() > deadline {
                let from = seen.len().saturating_sub(30);
                panic!("flooded: {what}; {} messages: {:#?}", seen.len(), &seen[from..]);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(msg) = tokio::time::timeout(left, self.messages.recv()).await else {
                panic!(
                    "timed out: {what}; status: {}; console: {:?}",
                    self.app.status,
                    self.app.console.iter().collect::<Vec<_>>()
                );
            };
            let msg = msg.unwrap();
            seen.push(match &msg {
                Msg::Cdp { event, .. } => event.method.clone(),
                Msg::Done { outcome, .. } => format!("{outcome:?}").chars().take(60).collect(),
                _ => String::new(),
            });
            self.update(msg);
        }
    }

    /// 잠시 동안 오는 메시지를 모두 처리한다.
    async fn idle(&mut self, millis: u64) {
        let end = tokio::time::Instant::now() + Duration::from_millis(millis);
        while let Ok(Some(msg)) = tokio::time::timeout_at(end, self.messages.recv()).await {
            self.update(msg);
            if tokio::time::Instant::now() > end {
                break;
            }
        }
    }

    /// 콘솔에 입력하고 결과 텍스트를 돌려준다. 오류면 `Err`.
    async fn js(&mut self, source: &str) -> Result<String, String> {
        self.keys("<Esc>2i");
        self.keys(source);
        self.keys("<CR><Esc>");
        self.until(source, |app| !app.running).await;
        let entry =
            self.app.console.iter().rev().find(|e| matches!(e.level, Level::Output | Level::Error)).unwrap();
        if entry.level == Level::Output { Ok(entry.text.clone()) } else { Err(entry.text.clone()) }
    }

    async fn js_until(&mut self, source: &str, expected: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let result = self.js(source).await;
            if result.as_deref() == Ok(expected) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out: {source}; last: {result:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn copied(&mut self) -> String {
        let copied = self.copied.clone();
        self.until("copy", move |_| !copied.lock().unwrap().is_empty()).await;
        self.copied.lock().unwrap().pop().unwrap()
    }

    fn curl_for(&self, shell: &Shell) -> String {
        to_curl(self.app.network.entries().get(self.app.cursor()).unwrap(), shell.kind).unwrap()
    }

    fn labels(&self) -> Vec<&str> {
        self.app.dom.rows().iter().map(|r| r.label.as_str()).collect()
    }
}

fn finished(app: &App, path: &str) -> bool {
    app.network.entries().iter().any(|r| r.url.ends_with(path) && r.finished.is_some())
}

fn output(app: &App) -> Option<String> {
    match &app.popup {
        Some(Popup::Output { pager } | Popup::Request { pager, .. }) => Some(pager.lines.join("\n")),
        Some(Popup::Code(code)) => Some(code.text.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn evaluates_with_shell_output() {
    let mut s = Session::open("").await;
    assert_eq!(s.js("sh`echo hi`.length").await.unwrap(), "2");
    assert_eq!(s.js("sh`echo '한글 \"q\" \\`x'`").await.unwrap(), "한글 \"q\" `x");
    assert_eq!(s.js("await Promise.resolve(3)").await.unwrap(), "3");
    assert_eq!(s.js("{a: 1}").await.unwrap(), "{a: 1}");
    assert_eq!(s.js("{ let b = 2; b }").await.unwrap(), "2");
    assert!(s.js("nope").await.unwrap_err().contains("ReferenceError"));
}

#[tokio::test]
async fn shell_failure_skips_js() {
    let mut s = Session::open("").await;
    let error = s.js("window.ran = 1; sh`vdev-no-such-cmd`").await.unwrap_err();
    assert!(error.contains("vdev-no-such-cmd"), "{error}");
    assert_eq!(s.js("typeof window.ran").await.unwrap(), "undefined");
}

#[tokio::test]
async fn page_text_is_not_expanded() {
    let mut s = Session::open("<script>console.log('sh`echo x`')</script>").await;
    s.until("page log", |app| app.console.iter().any(|e| e.text == "sh`echo x`")).await;
    assert_eq!(s.js("'sh`echo x`'").await.unwrap(), "sh`echo x`");
}

#[tokio::test]
async fn cancels_shell_and_busy_pages() {
    // 바쁜 페이지가 같은 렌더러를 쓰는 다른 테스트의 탭을 막지 않게 한다.
    let (mut s, _) = Session::serve_in(Arc::new(TestChrome::start()), "", vec![]).await;
    let sleep = if cfg!(windows) { "Start-Sleep 20" } else { "sleep 20" };
    for source in [format!("sh`{sleep}`"), "while (true) {}".into(), "await new Promise(() => {})".into()] {
        s.keys("<Esc>2i");
        s.keys(&source);
        s.keys("<CR>");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let begin = Instant::now();
        s.keys("<C-c>");
        s.until("cancel", |app| !app.running).await;
        assert!(begin.elapsed() < Duration::from_secs(2), "{source}");
        assert_eq!(s.js("1+1").await.unwrap(), "2", "after {source}");
    }
}

#[tokio::test]
async fn cancelling_a_wait_leaves_the_page_alone() {
    let mut s = Session::open("<script>window.n = 0; setInterval(() => { window.n++ }, 5)</script>").await;
    s.keys("2iawait new Promise(() => {})<CR>");
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.keys("<C-c>");
    s.until("cancel", |app| !app.running).await;
    s.js("window.n = 0").await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_ne!(s.js("window.n").await.unwrap(), "0", "timers must keep running");
}

#[tokio::test]
async fn search_reveals_deep_nodes() {
    let html = format!("{}<b id=deep>x</b>{}", "<div>".repeat(100), "</div>".repeat(100));
    let mut s = Session::open(&html).await;
    s.keys("/#deep<CR>");
    s.until("hit", |app| app.search().is_some_and(|h| h.total == 1)).await;
    assert_eq!(s.app.dom.rows()[s.app.cursor()].label, "<b id=\"deep\">x</b>");
    s.keys("/no-such-thing<CR>");
    s.until("no hit", |app| app.status_is_error && app.search().is_none()).await;
}

#[tokio::test]
async fn highlights_the_selected_element_in_the_browser() {
    let mut s =
        Session::open("<style>div{margin:40px;padding:20px;border:5px solid}</style><div id=box>x</div>")
            .await;
    let id = s.app.target.as_ref().unwrap().id.clone();
    let camera = s.chrome.browser().await.attach(&id, |_| {}, |_| {}).await.unwrap();
    let shoot = async || {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let png = camera.send("Page.captureScreenshot", serde_json::json!({})).await.unwrap();
        png["data"].as_str().unwrap().to_string()
    };
    s.keys("2");
    let plain = shoot().await;
    s.keys("1/#box<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    let highlighted = shoot().await;
    if let Ok(dir) = std::env::var("VDEV_SHOTS") {
        std::fs::write(format!("{dir}/highlight.b64"), &highlighted).unwrap();
    }
    assert_ne!(plain, highlighted);
    s.keys("2");
    assert_eq!(shoot().await, plain, "leaving Elements removes the highlight");
}

#[tokio::test]
async fn expands_and_follows_mutations() {
    let mut s = Session::open("<ul><li>a<li>b</ul>").await;
    s.keys("/ul<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    s.keys("l");
    s.until("children", |app| app.dom.rows().iter().any(|r| r.label == "<li>b</li>")).await;
    let script = "document.querySelector('li').remove(); document.body.id = 'x'; \
                  document.querySelector('ul').style.color = 'red'; 0";
    s.js(script).await.unwrap();
    s.until("mutations", |app| {
        let has = |label: &str| app.dom.rows().iter().any(|r| r.label == label);
        !has("<li>a</li>") && has("<body id=\"x\">") && has("<ul style=\"color: red;\">")
    })
    .await;
}

#[tokio::test]
async fn tree_matches_a_page_that_changes_while_loading() {
    let html = "<body><script>let n = 0; const add = () => { document.body.append(document.createElement('hr')); \
                if (++n < 300) setTimeout(add); else document.title = 'done'; }; add()</script>";
    let mut s = Session::open(html).await;
    s.js("await new Promise(r => { const t = setInterval(() => document.title == 'done' && r(clearInterval(t))) })").await.unwrap();
    s.js("document.body.append('end'); 0").await.unwrap();
    s.until("last node", |app| app.dom.rows().iter().any(|r| r.label == "\"end\"")).await;
    assert_eq!(s.labels().iter().filter(|l| **l == "<hr>").count(), 300);
}

#[tokio::test]
async fn copies_html_and_json() {
    let mut s = Session::open("<p id=p>한글 <b>b</b></p>").await;
    s.keys("/#p<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    s.keys("yy");
    assert_eq!(s.copied().await, "<p id=\"p\">한글 <b>b</b></p>");
    s.js("({a: {b: [1, 2, {c: '깊은 값'}]}})").await.unwrap();
    s.keys("yy");
    let want = "{\n  \"a\": {\n    \"b\": [\n      1,\n      2,\n      {\n        \"c\": \"깊은 값\"\n      }\n    ]\n  }\n}";
    assert_eq!(s.copied().await, want);
    s.js("window.loop = {n: 1n, m: new Map([[1, 'a']]), twice: [loop2 = {}, loop2]}; loop.self = loop")
        .await
        .unwrap();
    s.keys("yy");
    let json: serde_json::Value = serde_json::from_str(&s.copied().await).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "n": "1n", "m": [[1, "a"]], "twice": [{}, {}], "self": "[Circular]" })
    );
    s.js("document.querySelector('b')").await.unwrap();
    s.keys("yy");
    assert_eq!(s.copied().await, "<b>b</b>");
}

#[tokio::test]
async fn an_expired_object_is_not_exported_as_if_complete() {
    let mut s = Session::open("").await;
    s.js("({a: {b: 1}})").await.unwrap();
    s.runner.run(Effect::Export {
        item: ExportItem::RemoteJson { object_id: "gone".into(), fallback: "{a: Object}".into() },
        to: Destination::Clipboard,
    });
    s.until("refusal", |app| app.status_is_error).await;
    assert!(s.copied.lock().unwrap().is_empty());
}

#[tokio::test]
async fn half_an_emoji_does_not_hang() {
    let mut s = Session::open("").await;
    assert_eq!(s.js("'a😀'[1]").await.unwrap(), "\u{fffd}");
    s.js("({s: 'x'.repeat(50) + '😀'.repeat(60)})").await.unwrap();
}

#[tokio::test]
async fn saves_binary_bodies() {
    let bytes = vec![0x89, b'P', 0, 0xff, 13, 10];
    let script = "<script>fetch('/img').then(r => r.arrayBuffer())</script>";
    let (mut s, _) = Session::serve(script, vec![("/img", "image/png", bytes.clone())]).await;
    s.until("image", |app| finished(app, "/img")).await;
    s.keys("3/img<CR>yy");
    s.until("refusal", |app| app.status_is_error).await;
    assert!(s.app.status.contains("바이너리"), "{}", s.app.status);
    assert!(s.copied.lock().unwrap().is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("한글 이름.png");
    s.keys(&format!(":w {}<CR>", path.display()));
    s.until("write", |app| app.status.contains("6바이트")).await;
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// Chrome은 텍스트 본문을 이미 디코딩해서 준다. README에 적은 동작이다.
#[tokio::test]
async fn legacy_text_is_saved_as_utf8() {
    let euc_kr = vec![0xc7, 0xd1, 0xb1, 0xdb];
    let routes = vec![("/old", "text/plain; charset=euc-kr", euc_kr)];
    let (mut s, _) = Session::serve("<script>fetch('/old').then(r => r.text())</script>", routes).await;
    s.until("request", |app| finished(app, "/old")).await;
    s.keys("3/old<CR>yy");
    assert_eq!(s.copied().await, "한글");
}

#[tokio::test]
async fn missing_body_is_reported() {
    let mut s = Session::open("").await;
    let item = ExportItem::Body("no-such-request".into());
    s.runner.run(Effect::Export { item, to: Destination::Clipboard });
    s.until("error", |app| app.status_is_error).await;
    assert_eq!(s.js("1+1").await.unwrap(), "2");
}

#[tokio::test]
async fn files_are_not_overwritten_by_default() {
    let mut s = Session::open("").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.txt");
    std::fs::write(&path, "old").unwrap();
    s.js("'new'").await.unwrap();
    s.keys(&format!(":w {}<CR>", path.display()));
    s.until("refusal", |app| app.status_is_error).await;
    assert!(s.app.status.contains(":w!"), "{}", s.app.status);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
    s.keys(&format!(":w! {}<CR>", path.display()));
    s.until("write", |app| app.status.contains("3바이트")).await;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
}

#[tokio::test]
async fn pipes_to_local_commands() {
    let mut s = Session::open("").await;
    s.js("'b한글\\na\\n'").await.unwrap();
    s.keys(if cfg!(windows) { ":!sort.exe<CR>" } else { ":!sort<CR>" });
    s.until("output", |app| output(app).is_some()).await;
    assert_eq!(output(&s.app).unwrap(), "a\nb한글");
    s.keys("q:!vdev-no-such-cmd<CR>");
    s.until("failure", |app| !app.running).await;
    assert!(output(&s.app).unwrap_or(s.app.status.clone()).contains("vdev-no-such-cmd"));
}

#[tokio::test]
async fn copied_curl_repeats_the_request() {
    let shells: &[Option<&str>] = if cfg!(windows) { &[None, Some("powershell")] } else { &[None] };
    let bodies =
        [r#"it's "q" ’;$(x) `y` %20 \\ @z"#, r#"{"이름": "it's 한글 😀"}"#, "it's \"한글\"\r\n둘째 줄"];
    let calls: Vec<_> =
        bodies.iter().map(|b| format!("fetch('/echo?q=[1]', {{method: 'POST', body: {b:?}}})")).collect();
    let mut s =
        Session::open(&format!("<script>{}</script>", calls.join(".then(() => ") + &")".repeat(2))).await;
    let count = |app: &App| {
        app.network.entries().iter().filter(|r| r.url.ends_with("[1]") && r.finished.is_some()).count()
    };
    s.until("requests", |app| count(app) == 3).await;
    s.keys("3gg/echo<CR>");
    for body in bodies {
        s.keys("yc");
        let command = s.copied().await;
        for name in shells {
            let shell = Shell::detect(*name).unwrap();
            let command = if name.is_some() { s.curl_for(&shell) } else { command.clone() };
            let echoed = shell.run(&command, None, WAIT).await.unwrap();
            let same =
                |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap_or_else(|_| text.into());
            assert_eq!(same(&echoed), same(body), "{command}");
        }
        s.keys("n");
    }
}

#[tokio::test]
async fn shows_response_details() {
    let routes = vec![("/data", "application/json", br#"{"a":[1]}"#.to_vec())];
    let (mut s, _) = Session::serve("<script>fetch('/data')</script>", routes).await;
    s.until("request", |app| finished(app, "/data")).await;
    s.keys("3/data<CR><CR>");
    s.until("body", |app| output(app).is_some_and(|o| o.contains("\"a\": ["))).await;
}

#[tokio::test]
async fn recovers_from_a_closed_tab() {
    let mut s = Session::open("").await;
    let other = s.chrome.tab("about:blank").await;
    s.chrome.clone().close_tab(s.app.target.as_ref().unwrap().id.clone()).await;
    s.until("closed", |app| app.target.is_none()).await;
    assert!(s.app.status.contains(":tabs"), "{}", s.app.status);
    s.keys(":tabs<CR>");
    s.until("tabs", |app| matches!(app.popup, Some(Popup::Tabs { .. }))).await;
    s.attach(other).await;
    assert_eq!(s.js("1+1").await.unwrap(), "2");
}

/// 사용자의 클립보드를 쓰므로 `--ignored`로만 돌린다. 텍스트가 들어 있을 때만 바꾸고 되돌린다.
#[test]
#[ignore = "uses the real clipboard"]
fn system_clipboard_keeps_text() {
    let mut clipboard = arboard::Clipboard::new().unwrap();
    let Ok(before) = clipboard.get_text() else { return eprintln!("skipped: the clipboard holds no text") };
    let mut copy = system_clipboard();
    copy("한글 \"q\"\n둘째 줄".into()).unwrap();
    let copied = clipboard.get_text();
    copy(before).unwrap();
    assert_eq!(copied.unwrap().replace("\r\n", "\n"), "한글 \"q\"\n둘째 줄");
}

#[tokio::test]
async fn waits_for_a_page_stopped_by_a_dialog() {
    let mut s = Session::open("<title>dialog</title>").await;
    let browser = s.chrome.browser().await;
    let target = browser.new_tab("about:blank").await.unwrap();
    let (opened_tx, mut opened) = unbounded_channel();
    let on_event = move |e: vdev::cdp::client::CdpEvent| {
        let _ = opened_tx.send(e.method);
    };
    let other = browser.attach(&target.id, on_event, |_| {}).await.unwrap();
    other.send("Page.enable", serde_json::json!({})).await.unwrap();
    other.call("Runtime.evaluate", serde_json::json!({ "expression": "alert('hi')" }), |_| {});
    let dialog = async { while opened.recv().await.unwrap() != "Page.javascriptDialogOpening" {} };
    tokio::time::timeout(WAIT, dialog).await.unwrap();

    let close = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        other.send("Page.handleJavaScriptDialog", serde_json::json!({ "accept": true })).await.unwrap();
        other
    });
    s.attach(target).await;
    assert_eq!(s.js("1+1").await.unwrap(), "2");
    drop(close.await.unwrap());
}

/// Chrome을 다시 켜면 뒤에 있는 탭은 고를 때까지 불러오지 않는다. 창이 없으면 탭을 복원하지 않는다.
#[tokio::test]
#[ignore = "opens a browser window"]
async fn wakes_tabs_that_were_not_loaded() {
    let paths = ["/0", "/1", "/2", "/3", "/4", "/5", "/6", "/7", "/8", "/9", "/10", "/11"];
    let port = serve(paths.map(|path| (path, "text/html", b"<h1>awake</h1>".to_vec())).to_vec()).await;
    let urls: Vec<String> = paths.iter().map(|path| format!("http://127.0.0.1:{port}{path}")).collect();
    let chrome =
        TestChrome::start_in(tempfile::tempdir().unwrap(), &urls.iter().map(|u| &**u).collect::<Vec<_>>());
    tokio::time::sleep(Duration::from_secs(3)).await;
    let chrome = Arc::new(TestChrome::start_in(chrome.quit().await, &["--restore-last-session"]));
    tokio::time::sleep(Duration::from_secs(3)).await;

    let (mut s, _) = Session::serve_in(chrome.clone(), "", vec![]).await;
    let tabs = chrome.browser().await.tabs().await.unwrap();
    let last = tabs.into_iter().find(|t| t.url == urls[11]).unwrap();
    s.attach(last).await;
    s.js_until("document.querySelector('h1')?.textContent", "awake").await;
}

#[tokio::test]
async fn shows_styles_that_change() {
    let css = b".b { color: green; margin: 1px 2px }".to_vec();
    let html = "<link rel=stylesheet href=/app.css><div class=b style='color:red'>x</div>";
    let (mut s, _) = Session::serve(html, vec![("/app.css", "text/css", css)]).await;
    s.keys("/.b<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    s.update(Msg::Resize(120, 40));
    let has =
        |app: &App, kind, text: &str| app.styles.iter().any(|l| l.kind == kind && l.text.trim() == text);
    s.until("styles", |app| has(app, StyleKind::Property, "color: red;")).await;
    assert!(
        has(&s.app, StyleKind::Overridden, "color: green;")
            && has(&s.app, StyleKind::Property, "margin: 1px 2px;")
    );
    assert!(s.app.styles.iter().any(|l| l.source == "app.css:1"), "{:?}", s.app.styles);
    s.js("document.querySelector('.b').style.color = ''; 0").await.unwrap();
    s.keys("1");
    s.until("new styles", |app| has(app, StyleKind::Property, "color: green;")).await;
}

#[tokio::test]
async fn shows_and_deletes_storage() {
    let html = "<script>localStorage.a = '1'; localStorage.b = '2'; sessionStorage.s = '3'; document.cookie = 'c=4'</script>";
    let mut s = Session::open(html).await;
    let names = |app: &App| -> Vec<String> {
        let items =
            app.storage.iter().filter_map(|r| if let StorageRow::Item(i) = r { Some(&i.key) } else { None });
        items.cloned().collect()
    };
    s.keys("5");
    s.until("storage", |app| ["a", "b", "s", "c"].iter().all(|k| names(app).contains(&k.to_string()))).await;
    for key in ["a", "c"] {
        let at = s.app.storage.iter().position(|r| matches!(r, StorageRow::Item(i) if i.key == key)).unwrap();
        s.keys("gg");
        s.keys(&"j".repeat(at));
        s.keys("dd");
        s.until("delete", |app| !names(app).contains(&key.to_string())).await;
    }
    assert_eq!(s.js("localStorage.length + document.cookie").await.unwrap(), "1");
}

#[tokio::test]
async fn shows_source_files() {
    let (mut s, _) = Session::serve(
        "<script src=/a.js></script>",
        vec![("/a.js", "text/javascript", "// 한글\nlet a".into())],
    )
    .await;
    s.keys("4");
    s.until("sources", |app| app.sources.iter().any(|r| r.url.ends_with("/a.js"))).await;
    s.keys("/a.js<CR><CR>");
    s.until("content", |app| app.code().is_some_and(|c| c.text == "// 한글\nlet a" && c.rows.len() == 2))
        .await;
}

#[tokio::test]
async fn measures_the_page() {
    let mut s = Session::open("<h1>안녕</h1>").await;
    s.keys("6");
    let value = |app: &App, name: &str| {
        app.metrics.rows().into_iter().find(|r| r.name.starts_with(name)).map(|r| r.value)
    };
    s.until("metrics", |app| value(app, "Load").is_some_and(|v| v.ends_with("ms"))).await;
    s.update(Msg::Tick);
    s.until("cpu", |app| value(app, "CPU").is_some_and(|v| v.ends_with('%'))).await;
}

#[tokio::test]
async fn reloads_and_navigates() {
    let (mut s, port) = Session::serve("<p>one</p>", vec![("/two", "text/html", b"<p>two</p>".into())]).await;
    s.js("window.mark = 1").await.unwrap();
    s.keys("r");
    s.js_until("typeof window.mark", "undefined").await;
    s.keys(&format!(":goto 127.0.0.1:{port}/two<CR>1"));
    s.until("second page", |app| app.dom.rows().iter().any(|r| r.label == "<p>two</p>")).await;
    s.keys(":goto 127.0.0.1:1<CR>");
    s.until("failure", |app| app.status_is_error).await;
}

/// 스타일 화면에서 `text`가 든 줄로 간다.
async fn go_to_style(s: &mut Session, text: &str) {
    s.until(text, |app| app.styles_all.iter().any(|l| l.text.contains(text))).await;
    let at = s.app.styles_all.iter().position(|l| l.text.contains(text)).unwrap();
    s.keys("gg");
    s.keys(&"j".repeat(at));
}

/// 페이지에서 직접 확인한다. 콘솔에 입력하면 스타일 화면이 닫히기 때문에 다시 연다.
async fn computed(s: &mut Session, want: &str) {
    s.js_until(
        "(c => [c.color, c.width, c.top].join(' '))(getComputedStyle(document.querySelector('p')))",
        want,
    )
    .await;
    s.keys("1s");
}

#[tokio::test]
async fn edits_styles_in_the_page() {
    let html =
        "<style>\n/* 한글😀 */ p { color: red; width: 10px !important }\np { top: 1px }</style><p>x</p>";
    let mut s = Session::open(html).await;
    s.keys("/p<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    let row = s.labels().iter().position(|l| *l == "<p>x</p>").unwrap();
    s.keys("gg");
    s.keys(&"j".repeat(row));
    s.keys("s");
    go_to_style(&mut s, "color: red").await;
    s.keys("<CR><C-u>color: blue<CR>");
    go_to_style(&mut s, "color: blue").await;
    go_to_style(&mut s, "width: 10px").await;
    s.keys("<C-a>");
    go_to_style(&mut s, "width: 11px !important").await;
    s.keys("atop: 7px !important<CR>");
    go_to_style(&mut s, "top: 7px").await;
    computed(&mut s, "rgb(0, 0, 255) 11px 7px").await;

    go_to_style(&mut s, "color: blue").await;
    s.keys(" ");
    s.until("off", |app| app.styles_all.iter().any(|l| l.source == "꺼짐")).await;
    computed(&mut s, "rgb(0, 0, 0) 11px 7px").await;
    go_to_style(&mut s, "color: blue").await;
    s.keys(" ");
    s.until("on", |app| !app.styles_all.iter().any(|l| l.source == "꺼짐")).await;
    go_to_style(&mut s, "top: 7px").await;
    s.keys("dd");
    s.until("deleted", |app| !app.styles_all.iter().any(|l| l.text.contains("7px"))).await;
    computed(&mut s, "rgb(0, 0, 255) 11px 1px").await;
    go_to_style(&mut s, "element.style").await;
    s.keys("awidth: 50px !important<CR>");
    go_to_style(&mut s, "width: 50px").await;
    computed(&mut s, "rgb(0, 0, 255) 50px 1px").await;

    for want in ["rgb(0, 0, 255) 11px 1px", "rgb(0, 0, 255) 11px 7px", "rgb(0, 0, 0) 11px 7px"] {
        s.keys("u");
        s.until("undo", |app| app.status.contains("되돌렸습니다") || app.status_is_error).await;
        computed(&mut s, want).await;
    }
    go_to_style(&mut s, "width: 11px").await;
    s.keys("<CR>} b {<CR>");
    s.until("rejected", |app| app.status_is_error).await;
    s.keys("<Esc><Esc>");
    computed(&mut s, "rgb(0, 0, 0) 11px 7px").await;
}

#[tokio::test]
async fn edits_html_in_the_page() {
    let mut s = Session::open("<main><p>a</p><ul><li>1</li></ul><b>z</b></main>").await;
    let body = "document.querySelector('main').innerHTML";
    let row = |s: &Session, label: &str| s.labels().iter().position(|l| *l == label);
    s.keys("/main<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    let main = row(&s, "<main>").unwrap();
    s.keys("l");
    s.until("children", |app| app.dom.rows().iter().any(|r| r.label == "<p>a</p>")).await;
    let edit = async |s: &mut Session, label: &str, typed: &str| {
        let at = s.labels().iter().position(|l| *l == label).unwrap();
        s.keys("1gg");
        s.keys(&"j".repeat(at));
        s.keys("e");
        s.until("editor", |app| app.mode == Mode::Edit).await;
        s.keys(typed);
        s.until("edited", |app| app.status.contains("고쳤습니다") || app.status_is_error).await;
        assert!(!s.app.status_is_error, "{}", s.app.status);
    };
    let selected = |s: &Session| s.app.dom.rows()[s.app.cursor()].label.clone();
    let (h2, rest) = ("<h2 id=\"n\">new</h2>", "<i>y</i><b>z</b>");
    edit(&mut s, "<p>a</p>", &format!("i<C-e><C-u>{h2}<C-s>")).await;
    assert_eq!(selected(&s), h2, "the new node takes the place of the old one");
    edit(&mut s, "<b>z</b>", "i<i>y</i><Esc>:w<CR>").await;
    assert_eq!(selected(&s), "<b>z</b>", "the page keeps nodes that did not change");
    s.js_until(body, &format!("{h2}<ul><li>1</li></ul>{rest}")).await;

    let at = row(&s, "<ul>").unwrap();
    s.keys("1gg");
    s.keys(&"j".repeat(at));
    s.keys("dd");
    s.until("removed", |app| app.status.contains("지웠습니다")).await;
    assert_eq!(selected(&s), "<i>y</i>");
    s.js_until(body, &format!("{h2}{rest}")).await;
    s.keys("1uuu");
    s.js_until(body, "<p>a</p><ul><li>1</li></ul><b>z</b>").await;
    s.keys("1<C-r>");
    s.js_until(body, &format!("{h2}<ul><li>1</li></ul><b>z</b>")).await;

    s.keys("1gg");
    s.keys(&"j".repeat(main));
    s.keys("v");
    s.until("whole", |app| output(app).is_some_and(|o| o.contains("<li>1</li>"))).await;
}

#[tokio::test]
async fn edits_storage_in_the_page() {
    let mut s = Session::open("<script>localStorage.k = 'old'</script>").await;
    s.keys("5");
    let find = |app: &App| app.storage.iter().position(|r| matches!(r, StorageRow::Item(i) if i.key == "k"));
    s.until("storage", |app| find(app).is_some()).await;
    let at = find(&s.app).unwrap();
    s.keys(&"j".repeat(at));
    s.keys("ei한글<CR><C-s>");
    s.js_until("localStorage.k", "한글\nold").await;
}

#[tokio::test]
async fn edits_cookies_in_the_page() {
    // 쿠키는 포트를 가리지 않아서 다른 테스트와 섞이지 않게 따로 띄운다.
    let chrome = Arc::new(TestChrome::start());
    let html = "<script>document.cookie = 'k=old; max-age=1000; SameSite=Lax'</script>";
    let (mut s, _) = Session::serve_in(chrome, html, vec![]).await;
    let find = |app: &App, name: &str| {
        app.storage.iter().position(|r| matches!(r, StorageRow::Item(i) if i.key == name))
    };
    s.keys("5");
    s.until("cookie", |app| find(app, "k").is_some()).await;
    s.keys(&"j".repeat(find(&s.app, "k").unwrap()));
    s.keys("e");
    s.until("editor", |app| app.mode == Mode::Edit).await;
    let text = s.app.prompt.text().to_string();
    assert!(text.starts_with("k=old\nPath=/\nMax-Age=") && text.ends_with("\nSameSite=Lax"), "{text}");
    s.keys("ccname=a=b c<C-s>");
    s.until("renamed", |app| find(app, "name").is_some()).await;
    s.js_until("document.cookie", "name=a=b c").await;

    s.keys("5aextra=1; Max-Age=500<CR>");
    s.until("added", |app| find(app, "extra").is_some()).await;
    s.js_until("document.cookie.split('; ').sort().join()", "extra=1,name=a=b c").await;
    s.keys("5azz=1; SameSite=None<CR>");
    s.until("refused", |app| app.status_is_error || app.status.contains("zz")).await;
    assert!(s.app.status_is_error, "{}", s.app.status);
}

#[tokio::test]
async fn edits_selectors_and_adds_rules() {
    let html = "<style>.no, p.a { color: red }\n.no { top: 0 }</style><p class=a>x</p><b>y</b>";
    let mut s = Session::open(html).await;
    let colors = "[...document.querySelectorAll('p, b')].map(e => getComputedStyle(e).color).join(' ')";
    let (red, black, blue) = ("rgb(255, 0, 0)", "rgb(0, 0, 0)", "rgb(0, 0, 255)");
    s.keys("/p.a<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    s.keys("s");
    go_to_style(&mut s, "p.a {").await;
    s.keys("<CR>");
    assert_eq!(s.app.prompt.text(), ".no, p.a");
    s.keys("<C-u>p, b<CR>");
    s.until("edited", |app| app.styles_all.iter().any(|l| l.text == "p {" && l.source.ends_with(":1"))).await;
    s.js_until(colors, &format!("{red} {red}")).await;

    s.keys("1s");
    go_to_style(&mut s, "color: red").await;
    s.keys("o");
    assert_eq!(s.app.prompt.text(), "p.a");
    for (typed, count) in [("", 1), ("<C-u>p:not(.b)", 2)] {
        s.keys(typed);
        s.keys("<CR>");
        let added = |app: &App| app.styles_all.iter().filter(|l| l.source.starts_with("vdev")).count();
        s.until("rule", |app| added(app) == count).await;
        s.keys("o");
    }
    s.keys("<Esc>acolor: blue !important<CR>");
    s.until("declaration", |app| app.styles_all.iter().any(|l| l.text.contains("blue"))).await;
    s.js_until(colors, &format!("{blue} {red}")).await;
    s.keys("1uuuu");
    s.js_until(colors, &format!("{red} {black}")).await;
}

#[tokio::test]
async fn follows_other_tabs() {
    let mut s = Session::open("").await;
    s.keys(":tabs<CR>");
    s.until("tabs", |app| app.popup.is_some()).await;
    let page = serve(vec![(
        "/",
        "text/html",
        b"<title>first</title><script>setTimeout(() => document.title = 'second', 300)</script>".into(),
    )])
    .await;
    let shows = |app: &App, id: &str, title: &str| match &app.popup {
        Some(Popup::Tabs { targets, .. }) => targets.iter().any(|t| t.id == id && t.title.contains(title)),
        _ => false,
    };
    let tab = s.chrome.tab(&format!("localhost:{page}")).await;
    s.until("new title", |app| shows(app, &tab.id, "second")).await;
    s.chrome.close_tab(tab.id.clone()).await;
    s.until("closed", |app| app.popup.is_some() && !shows(app, &tab.id, "")).await;
}

impl Session {
    /// 1초마다 오는 `Tick`까지 보내면서 기다린다.
    async fn live(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + WAIT;
        let mut ticks = tokio::time::interval(Duration::from_millis(200));
        while !done(&self.app) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}; status: {}; {:?}",
                self.app.status,
                self.labels()
            );
            let msg = tokio::select! {
                msg = self.messages.recv() => msg.unwrap(),
                _ = ticks.tick() => Msg::Tick,
            };
            self.update(msg);
        }
    }
}

#[tokio::test]
async fn open_views_follow_the_page() {
    let html = "<link rel=stylesheet href=/app.css><p id=n>0</p><script>let n = 0; localStorage.live = 0;
        setInterval(() => { n++; document.querySelector('p').textContent = n; localStorage.live = n }, 100);
        setTimeout(() => { const s = document.createElement('script'); s.src = '/late.js'; document.head.append(s) }, 1500);
        </script>";
    let routes = vec![
        ("/app.css", "text/css", b"p { color: red }".to_vec()),
        ("/late.js", "text/javascript", b"1".to_vec()),
    ];
    let (mut s, _) = Session::serve(html, routes).await;
    s.keys("4");
    s.live("late file", |app| app.sources.iter().any(|r| r.url.ends_with("/late.js"))).await;
    s.keys("1/#n<CR>");
    s.live("hit", |app| app.search().is_some()).await;
    s.keys("s");
    go_to_style(&mut s, "color: red").await;
    s.keys("atop: 7px<CR>");
    s.live("edited", |app| app.styles_all.iter().any(|l| l.text.contains("7px"))).await;
    s.keys("4/app.css<CR><CR>");
    s.live("edited file", |app| output(app).is_some_and(|o| o.contains("color: red; top: 7px;"))).await;

    s.keys("q1");
    s.keys("v");
    s.live("node", |app| output(app).is_some_and(|o| o.contains("<p"))).await;
    let first = output(&s.app).unwrap();
    s.live("changed node", |app| output(app).is_some_and(|o| o != first)).await;

    s.keys("q5");
    let find =
        |app: &App| app.storage.iter().position(|r| matches!(r, StorageRow::Item(i) if i.key == "live"));
    s.live("storage", |app| find(app).is_some()).await;
    s.keys(&"j".repeat(find(&s.app).unwrap()));
    s.keys("<CR>");
    let first = output(&s.app).unwrap();
    s.live("changed value", |app| output(app).is_some_and(|o| o != first)).await;
}

#[tokio::test]
async fn keeps_the_selection_after_a_reload() {
    let html = "<main></main><script>setTimeout(() => {
        document.querySelector('main').innerHTML = '<p>a</p><p class=late>b</p>' }, 700)</script>";
    let mut s = Session::open(html).await;
    s.js_until("document.querySelectorAll('p').length", "2").await;
    s.keys("1/p.late<CR>");
    s.until("hit", |app| app.search().is_some()).await;
    s.keys("s");
    go_to_style(&mut s, "element.style").await;
    s.runner.run(Effect::Reload { hard: false });
    s.until("reloading", |app| app.popup.is_none()).await;
    s.live("restored", |app| matches!(app.popup, Some(Popup::Styles { .. }))).await;
    let row = &s.app.dom.rows()[s.app.dom.row_of(s.app.dom.selected).unwrap()];
    assert_eq!(row.label, "<p class=\"late\">b</p>");
}

/// `localhost`는 `127.0.0.1`과 다른 사이트라서 iframe이 다른 프로세스에서 돈다.
const OUTSIDE: &str = "<iframe id=out></iframe>
    <script>out.src = 'http://localhost:' + location.port + '/inner'</script>";

const INNER: &str = "<style>.box { color: red }</style><p class=box>안쪽 글</p>
    <script>console.log('iframe에서'); fetch('/data')</script>";

fn inner_routes() -> Vec<Route> {
    let html = "text/html; charset=utf-8";
    vec![("/inner", html, INNER.into()), ("/data", "application/json", "{\"n\":1}".into())]
}

#[tokio::test]
async fn shows_and_edits_cross_origin_iframes() {
    let (mut s, _) = Session::serve(OUTSIDE, inner_routes()).await;
    s.until("iframe log", |app| app.console.iter().any(|e| e.text == "iframe에서")).await;
    s.until("iframe request", |app| finished(app, "/data") && finished(app, "/inner")).await;
    s.js_until("document.readyState", "complete").await;
    s.keys("1/.box<CR>");
    s.until("hit", |app| app.dom.rows().iter().any(|r| r.label.contains("안쪽 글"))).await;
    assert!(s.labels().iter().any(|l| l.starts_with("#document http://localhost")), "{:?}", s.labels());
    let node = s.app.dom.selected;

    // 스타일도 iframe의 것을 보고 고친다.
    s.keys("s");
    s.until("styles", |app| app.styles_all.iter().any(|l| l.text == "  color: red;")).await;
    let at = s.app.styles_all.iter().position(|l| l.text == "  color: red;").unwrap();
    s.keys("gg");
    s.keys(&"j".repeat(at));
    s.keys("<CR><C-u>color: blue<CR>");
    s.until("edited", |app| app.styles_all.iter().any(|l| l.text == "  color: blue;")).await;
    s.keys("u");
    s.until("undone", |app| app.styles_all.iter().any(|l| l.text == "  color: red;")).await;
    s.keys("<Esc>e");
    s.until("html", |app| app.in_editor()).await;
    s.keys("<C-u><C-s>");
    s.keys("<Esc><Esc>");
    assert_eq!(s.app.dom.element_for(node), Some(node));
    s.keys("dd");
    s.until("removed", |app| !app.dom.contains(node) && app.status.contains("지웠습니다")).await;
    s.keys("u");
    s.until("restored", |app| app.dom.rows().iter().any(|r| r.label.contains("안쪽 글"))).await;

    // iframe이 받은 본문은 그 프로세스에만 있다.
    s.keys("3/data<CR><CR>");
    s.until("body", |app| output(app).is_some_and(|t| t.contains("\"n\": 1"))).await;
    s.keys("q4");
    s.until("iframe file", |app| app.sources.iter().any(|r| r.url.ends_with("/inner"))).await;
    s.keys("/inner<CR><CR>");
    s.until("file", |app| output(app).is_some_and(|t| t.contains("안쪽 글"))).await;

    s.keys("q");
    s.js("out.remove()").await.unwrap();
    s.until("gone", |app| !app.dom.rows().iter().any(|r| r.label.contains("#document"))).await;
}

#[tokio::test]
async fn shows_same_origin_iframes() {
    let (mut s, _) = Session::serve("<iframe src=/inner></iframe>", inner_routes()).await;
    s.js_until("frames[0].document.readyState", "complete").await;
    s.keys("1/iframe<CR>");
    s.until("iframe", |app| app.dom.rows().iter().any(|r| r.label.contains("<iframe"))).await;
    s.keys("/.box<CR>");
    s.until("hit", |app| app.dom.rows().iter().any(|r| r.label.contains("안쪽 글"))).await;
    s.js("frames[0].document.querySelector('.box').textContent = '바뀜'").await.unwrap();
    s.until("live", |app| app.dom.rows().iter().any(|r| r.label.contains("바뀜"))).await;
}

const SCRIPT: &str = "function add(a, b) {
  const sum = a + b;
  return sum;
}
function outer(list) {
  const user = { name: '철수', tags: list };
  const total = add(list[0], list[1]);
  return total + user.name.length;
}";

async fn with_script() -> (Session, u16) {
    let routes: Vec<Route> = vec![("/app.js", "text/javascript", SCRIPT.into())];
    Session::serve("<script src=/app.js></script>", routes).await
}

async fn open_script(s: &mut Session) {
    s.keys("4");
    s.until("files", |app| app.sources.iter().any(|r| r.url.ends_with("/app.js"))).await;
    s.keys("/app.js<CR><CR>");
    s.until("code", |app| app.code().is_some()).await;
}

fn stopped(app: &App) -> Option<usize> {
    app.code().and_then(|code| app.paused_in(code)).map(|(line, _)| line + 1)
}

fn variable(app: &App, name: &str) -> Option<String> {
    let found = app.debugger.variables.iter().find(|v| v.property.name == name);
    found.map(|v| v.property.value.clone())
}

#[tokio::test]
async fn debugs_with_breakpoints() {
    let (mut s, _) = with_script().await;
    open_script(&mut s).await;
    s.keys("jb");
    s.until("breakpoint", |app| app.debugger.breakpoints.len() == 1).await;
    assert_eq!((s.app.debugger.breakpoints[0].line, s.app.debugger.breakpoints[0].bound), (1, true));

    s.keys("q2iouter([3, 4])<CR>");
    s.until("pause", |app| stopped(app) == Some(2) && variable(app, "a").is_some()).await;
    assert_eq!((variable(&s.app, "a").unwrap(), variable(&s.app, "b").unwrap()), ("3".into(), "4".into()));
    s.keys("J");
    s.until("step", |app| stopped(app) == Some(3) && variable(app, "sum").as_deref() == Some("7")).await;

    // 멈춘 자리의 변수를 콘솔에서 쓴다.
    s.keys("ia + sum<CR><Esc>");
    s.until("evaluated", |app| app.console.iter().any(|e| e.text == "10")).await;

    // 부른 함수의 변수를 본다.
    s.keys("4s");
    s.until("code", |app| stopped(app) == Some(3)).await;
    s.keys("ggjj<CR>");
    s.until("outer", |app| stopped(app) == Some(7) && variable(app, "user").is_some()).await;
    s.keys("c");
    s.until("finished", |app| app.debugger.paused().is_none()).await;
    s.until("result", |app| app.console.iter().any(|e| e.level == Level::Output && e.text == "9")).await;

    // 조건이 맞을 때만 멈춘다.
    s.keys("4");
    if s.app.code().is_none() {
        open_script(&mut s).await;
    }
    s.keys("ggjBa === 5<CR>");
    s.until("condition", |app| app.debugger.breakpoints.iter().any(|b| b.condition == "a === 5")).await;
    assert_eq!(s.app.debugger.breakpoints.len(), 1);
    assert_eq!(s.js("outer([1, 1])").await.unwrap(), "4");
    s.keys("2iouter([5, 1])<CR>");
    s.until("conditional pause", |app| stopped(app) == Some(2)).await;
    // 멈춘 채로 새로고침해도 풀린다. 중단점은 남는다.
    s.keys("r");
    s.until("reloaded", |app| app.debugger.paused().is_none() && finished(app, "/app.js")).await;
    s.js_until("document.readyState", "complete").await;
    s.keys("2iouter([5, 1])<CR>");
    s.until("pause after reload", |app| stopped(app) == Some(2)).await;
    s.keys("b");
    s.keys("c");
    s.until("released", |app| app.debugger.paused().is_none()).await;
    assert_eq!(s.js("outer([5, 1])").await.unwrap(), "8");
}

#[tokio::test]
async fn stops_at_debugger_statements_and_exceptions() {
    let html = "<p>x</p>\n<script>\nfunction stop() {\n  let inside = 1;\n  debugger;\n  return inside;\n}\n</script>";
    let mut s = Session::open(html).await;
    s.keys("2istop()<CR>");
    s.until("inline pause", |app| stopped(app) == Some(5) && variable(app, "inside").is_some()).await;
    assert!(output(&s.app).unwrap().starts_with("<p>x</p>"), "shows the whole document");
    s.keys("c");
    s.until("finished", |app| app.console.iter().any(|e| e.level == Level::Output && e.text == "1")).await;
    s.keys(":breakpoints off<CR>");
    assert_eq!(s.js("stop()").await.unwrap(), "1");
    s.keys("1:breakpoints on<CR>:catch on<CR>");
    s.keys("2isetTimeout(() => nope(), 0)<CR><Esc>");
    s.until("exception", |app| app.debugger.paused().is_some_and(|p| p.reason.contains("nope"))).await;
    s.keys("c");
    s.until("running", |app| app.debugger.paused().is_none()).await;
}

#[tokio::test]
async fn a_paused_page_runs_again_when_vdev_leaves() {
    let mut s = Session::open("<script>function stop() { debugger; window.after = 1 }</script>").await;
    let target = s.app.target.clone().unwrap();
    s.keys("2isetTimeout(stop, 0)<CR>");
    s.until("pause", |app| app.debugger.paused().is_some()).await;
    s.attach(target).await;
    s.js_until("window.after", "1").await;
}

#[tokio::test]
async fn breakpoints_work_in_cross_origin_iframes() {
    let inner = "<script src=/app.js></script><script>setInterval(() => add(1, 2), 50)</script>";
    let routes: Vec<Route> = vec![
        ("/app.js", "text/javascript", SCRIPT.into()),
        ("/inner", "text/html; charset=utf-8", inner.into()),
    ];
    let (mut s, _) = Session::serve(OUTSIDE, routes).await;
    s.until("iframe script", |app| finished(app, "/app.js")).await;
    s.js_until("document.readyState", "complete").await;
    open_script(&mut s).await;
    s.keys("jb");
    s.until("pause", |app| stopped(app) == Some(2) && variable(app, "b").as_deref() == Some("2")).await;
    // iframe만 멈추고 페이지는 계속 돈다.
    s.keys("J");
    s.until("step", |app| stopped(app) == Some(3)).await;
    s.js("out.remove()").await.ok();
    s.until("alive", |app| app.target.is_some()).await;
}

#[tokio::test]
async fn edited_files_survive_a_reload() {
    let routes: Vec<Route> = vec![
        ("/app.js", "text/javascript", "window.name2 = 'old';".into()),
        ("/a.css", "text/css", "p { color: red }".into()),
    ];
    let html = "<link rel=stylesheet href=/a.css><p>x</p><script src=/app.js></script>";
    let (mut s, _) = Session::serve(html, routes).await;
    open_script(&mut s).await;
    s.keys("ei");
    for _ in 0.."window.name2 = 'old';".len() {
        s.update(Msg::Key { key: KeyEvent::from(KeyCode::Delete), burst: false });
    }
    s.keys("window.name2 = '새것';<C-s>");
    s.keys("r");
    s.js_until("window.name2", "새것").await;

    s.keys("4");
    s.until("list", |app| app.sources.iter().any(|r| r.url.ends_with("/a.css"))).await;
    s.keys("/a.css<CR>e");
    s.until("editor", |app| app.in_editor()).await;
    s.keys("ip { margin: 7px } <C-s>");
    s.js_until("getComputedStyle(document.querySelector('p')).margin", "7px").await;
    s.keys("r");
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.js_until("document.readyState + getComputedStyle(document.querySelector('p')).margin", "complete7px")
        .await;

    s.keys("4");
    s.keys("/app.js<CR>dd");
    s.keys("r");
    s.js_until("window.name2", "old").await;
}

#[tokio::test]
async fn intercepts_requests() {
    let routes: Vec<Route> =
        vec![("/api", "application/json", "{\"v\":1}".into()), ("/other", "text/plain", "other".into())];
    let (mut s, _) = Session::serve("", routes).await;
    let get = "await fetch('/api').then(r => r.text(), e => 'failed')";
    assert_eq!(s.js(get).await.unwrap(), "{\"v\":1}");
    s.keys("3/api<CR>x");
    s.js_until(get, "failed").await;
    s.keys("3Nx");
    s.js_until(get, "{\"v\":1}").await;

    // 응답을 바꾼다.
    s.keys("3Ge");
    s.until("answer", |app| app.in_editor()).await;
    assert!(s.app.prompt.text().starts_with("200\n") && s.app.prompt.text().ends_with("\"v\": 1\n}"));
    s.keys("cc418<Esc>ZZ");
    s.js_until(
        "await fetch('/api').then(r => r.status + (r.headers.get('content-type') || ''))",
        "418application/json",
    )
    .await;
    assert!(s.app.network.entries().iter().any(|r| r.answered && r.http_status == Some(418)));
    s.keys(":rules<CR>dd<Esc>");

    // 멈춘 요청을 다른 주소로 보낸다.
    s.keys("3Gb");
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.keys("2ifetch('/api').then(r => r.text()).then(t => window.got = t); 0<CR><Esc>");
    s.until("held", |app| !app.intercept.held.is_empty()).await;
    s.keys("3Ge");
    assert!(s.app.in_editor(), "{}", s.app.status);
    s.keys("cc");
    let (_, port) = s.app.target.as_ref().unwrap().url.trim_end_matches('/').rsplit_once(':').unwrap();
    let line = format!("GET http://127.0.0.1:{port}/other<C-s>");
    s.keys(&line);
    s.js_until("window.got", "other").await;
}

#[tokio::test]
async fn emulates_and_takes_screenshots() {
    let mut s = Session::open("<meta name=viewport content='width=device-width'>").await;
    s.keys(":device mobile<CR>");
    s.js_until("innerWidth + ' ' + navigator.maxTouchPoints", "390 1").await;
    s.keys(":device off<CR>:throttle offline<CR>");
    s.js_until("await fetch('/').then(() => 'ok', () => 'offline')", "offline").await;
    s.keys(":throttle off<CR>");
    s.js_until("await fetch('/').then(() => 'ok', () => 'offline')", "ok").await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    s.keys(&format!(":shot {}<CR>", path.display()));
    s.until("shot", |app| app.status.contains("썼습니다")).await;
    assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
    s.keys("1");
    s.until("selected", |app| app.dom.element_for(app.dom.selected).is_some()).await;
    s.js_until("$0.tagName", "HTML").await;
}

#[tokio::test]
async fn records_messages() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        while let Some(Ok(message)) = socket.next().await {
            let reply = format!("받음 {message}");
            socket.send(reply.into()).await.unwrap();
        }
    });
    let routes: Vec<Route> = vec![("/events", "text/event-stream", "data: 소식\n\n".into())];
    let (mut s, _) = Session::serve("", routes).await;
    s.js(&format!("w = new WebSocket('ws://127.0.0.1:{port}/'); w.onopen = () => w.send('안녕'); 0"))
        .await
        .unwrap();
    s.until("echo", |app| app.network.entries().iter().any(|r| r.messages.len() == 2)).await;
    s.keys("3/ws:<CR><CR>");
    let shown = output(&s.app).unwrap();
    assert!(shown.contains("↑ 안녕\n↓ 받음 안녕") && shown.contains("101"), "{shown}");
    s.js("e = new EventSource('/events'); e.onmessage = () => e.close(); 0").await.unwrap();
    let got = |app: &App| app.network.entries().iter().any(|r| r.messages.iter().any(|m| m.text == "소식"));
    s.until("event", got).await;
}

#[tokio::test]
async fn breaks_inside_minified_lines_and_edited_pages() {
    let filler = "0,".repeat(60);
    let text =
        format!("function a(){{[{filler}0];return 1}}function b(){{[{filler}0];let inside=2;return inside}}");
    let html = "<h1>old</h1><script src=/min.js></script>";
    let (mut s, _) = Session::serve(html, vec![("/min.js", "text/javascript", text.into())]).await;
    s.keys("4");
    s.until("files", |app| app.sources.iter().any(|r| r.url.ends_with("/min.js"))).await;
    s.keys("/min.js<CR><CR>");
    s.until("code", |app| app.code().is_some_and(|c| c.rows.len() > 2)).await;
    s.keys("/let inside<CR>b");
    s.until("breakpoint", |app| app.debugger.breakpoints.len() == 1).await;
    assert!(s.app.debugger.breakpoints[0].column > 200);
    s.keys("q2ia(); b()<CR>");
    s.until("pause", |app| stopped(app) == Some(1) && variable(app, "inside").is_some()).await;
    s.keys("c");
    s.until("running", |app| app.debugger.paused().is_none()).await;

    s.keys("q4gge");
    s.until("editor", |app| app.in_editor()).await;
    s.keys("i<h2>new</h2><C-s>r");
    s.js_until(
        "document.querySelector('h2')?.textContent + document.querySelector('h1')?.textContent",
        "newold",
    )
    .await;
}

#[tokio::test]
async fn debugs_and_runs_js_in_workers() {
    let worker = "console.log('워커에서');\nself.twice = n => {\n  const r = n * 2;\n  return r;\n};\n\
        onmessage = e => postMessage(twice(e.data));\nfetch('/data');";
    let routes: Vec<Route> = vec![
        ("/w.js", "text/javascript; charset=utf-8", worker.into()),
        ("/data", "application/json", "{\"n\":1}".into()),
    ];
    let html = "<script>w = new Worker('/w.js', { name: '셈' }); w.onmessage = e => got = e.data</script>";
    let (mut s, _) = Session::serve(html, routes).await;
    s.until("worker log", |app| app.console.iter().any(|e| e.text == "워커에서")).await;
    s.until("worker request", |app| finished(app, "/data")).await;
    assert_eq!(s.app.console.iter().filter(|e| e.text == "워커에서").count(), 1);

    // 콘솔을 워커로 옮긴다.
    s.keys("<Esc>2sj<CR>");
    assert!(s.app.place_name().is_some_and(|p| p.contains("셈")), "{:?}", s.app.spots());
    s.keys("twice(21) + typeof document<CR>");
    s.until("worker value", |app| app.console.iter().any(|e| e.text == "42undefined")).await;
    s.keys("<Esc>2sgg<CR>");
    assert_eq!(s.js("typeof document").await.unwrap(), "object");

    // 워커가 보낸 요청도 가로챈다.
    s.keys("3/data<CR>x");
    s.idle(200).await;
    s.keys("2sj<CR>await fetch('/data').then(() => 'ok', () => '막힘')<CR>");
    s.until("blocked", |app| app.console.iter().any(|e| e.text == "막힘" || e.text == "ok")).await;
    assert!(s.app.console.iter().any(|e| e.text == "막힘"));
    s.keys("<Esc>3x2sgg<CR><Esc>");

    s.keys("4");
    s.until("worker file", |app| app.sources.iter().any(|r| r.url.ends_with("/w.js"))).await;
    s.keys("/w.js<CR><CR>");
    s.until("code", |app| app.code().is_some()).await;
    s.keys("jjb");
    s.until("breakpoint", |app| app.debugger.breakpoints.len() == 1).await;
    s.js("w.postMessage(4)").await.unwrap();
    s.until("pause", |app| stopped(app) == Some(3) && variable(app, "n").as_deref() == Some("4")).await;
    s.keys("J");
    s.until("step", |app| stopped(app) == Some(4)).await;
    s.keys("ir * 100<CR><Esc>");
    s.until("value in the worker", |app| app.console.iter().any(|e| e.text == "800")).await;
    s.keys("4c");
    s.js_until("window.got", "8").await;
    // 새로고침하면 워커도 새로 뜨지만 중단점은 남는다.
    s.keys("4r");
    s.js_until("document.readyState + typeof window.got", "completeundefined").await;
    s.js("setTimeout(() => w.terminate(), 3000); w.postMessage(5)").await.unwrap();
    s.until("pause again", |app| variable(app, "n").as_deref() == Some("5")).await;
    s.until("gone", |app| app.debugger.paused().is_none() && app.spots().len() == 1).await;
}

#[tokio::test]
async fn runs_js_inside_iframes() {
    let inner = "<script>var where = 'inner ' + location.hostname</script>";
    let html = "<iframe src=/inner></iframe><iframe id=out></iframe>
        <script>var where = 'top'; out.src = 'http://localhost:' + location.port + '/inner'</script>";
    let routes: Vec<Route> = vec![("/inner", "text/html", inner.into())];
    let (mut s, _) = Session::serve(html, routes).await;
    let both = |app: &App| app.spots().iter().filter(|(_, name)| name.contains("/inner")).count() == 2;
    s.until("iframes", both).await;
    for host in ["127.0.0.1", "localhost"] {
        let at = s.app.spots().iter().position(|(_, name)| name.contains(host)).unwrap();
        s.keys("<Esc>2sgg");
        s.keys(&"j".repeat(at));
        s.keys("<CR>where<CR>");
        let want = format!("inner {host}");
        s.until(&want, |app| app.console.iter().any(|e| e.text == want)).await;
    }
    // 고른 iframe을 새로고침해도 그 iframe에 머문다.
    s.keys("location.reload(); 0<CR>");
    s.until("reload", |app| !app.running).await;
    s.js_until("where", "inner localhost").await;
    s.keys("<Esc>2sgg<CR>");
    assert_eq!(s.js("where").await.unwrap(), "top");
    s.js("out.remove()").await.unwrap();
    s.idle(700).await;
    let logs: Vec<_> = s.app.console.iter().rev().take(4).map(|e| e.text.clone()).collect();
    assert_eq!(s.app.spots().len(), 2, "{:?} {logs:?}", s.app.spots());
}

#[tokio::test]
async fn completes_from_the_page_without_side_effects() {
    let html = "<script>var counted = 0;
        var thing = { alpha: 1, beta: { deep: 'x' }, get trap() { counted++; return {} }, run() { counted++; return {} } };
        const lexical = 1;
        function stop(local) { const inside = { found: 1 }; debugger; }</script>";
    let mut s = Session::open(html).await;
    let items = |app: &App| app.completion().map_or(vec![], |c| c.items.clone());
    s.keys("<Esc>2i");
    for (typed, want) in [
        ("lexi", "lexical"),
        ("thi", "thing"),
        ("thing.", "alpha"),
        ("thing.beta.de", "deep"),
        ("thing.beta.deep.toUpp", "toUpperCase"),
        ("document.bod", "body"),
        ("document.body.childr", "children"),
        ("[1,2].filt", "filter"),
        ("x = 1 + docu", "document"),
    ] {
        s.keys("<C-u>");
        s.keys(typed);
        s.until(typed, |app| items(app).first().is_some_and(|i| i == want)).await;
    }
    // 부작용이 있는 식은 미리 실행하지 않는다.
    for typed in ["thing.trap.", "thing.run().", "nope.", "thing.beta.none."] {
        s.keys("<C-u>");
        s.keys(typed);
        s.idle(150).await;
        assert!(items(&s.app).is_empty(), "{typed} {:?}", items(&s.app));
    }
    s.keys("<C-u>");
    assert_eq!(s.js("counted").await.unwrap(), "0");

    // 멈춘 자리의 변수도 완성한다.
    s.keys("2istop(1)<CR>");
    s.until("pause", |app| app.debugger.paused().is_some()).await;
    s.keys("ilo");
    s.until("local", |app| items(app).contains(&"local".into())).await;
    s.keys("<C-u>inside.");
    s.until("inside", |app| items(app).first().is_some_and(|i| i == "found")).await;
    s.keys("<C-u><Esc>4c");
    s.until("running", |app| app.debugger.paused().is_none()).await;
}

const ORIGINAL: &str = "type Item = { n: number };
function total(items: Item[]) {
  let sum = 0;
  for (const item of items) sum += item.n;
  return sum;
}";

/// 첫 줄과 마지막 줄은 번들러가 넣은 것이고, 나머지는 원본의 둘째 줄부터와 한 줄씩 맞는다.
fn bundle(first: &str, map: &str) -> String {
    format!(
        "{first}\nfunction total(items) {{\n  let sum = 0;\n  for (const item of items) sum += item.n;\n  \
         return sum;\n}}\nwindow.total = total;\n//# sourceMappingURL={map}"
    )
}

fn source_map(content: bool) -> String {
    let text = if content { format!("{ORIGINAL:?}") } else { "null".into() };
    format!(
        r#"{{"version":3,"sources":["../src/total.ts"],"sourcesContent":[{text}],"mappings":";AACA;AACA;AACA;AACA;AACA;A"}}"#
    )
}

#[tokio::test]
async fn debugs_through_source_maps() {
    use base64::prelude::{BASE64_STANDARD, Engine};
    for inline in [false, true] {
        let data = format!("data:application/json;base64,{}", BASE64_STANDARD.encode(source_map(true)));
        let routes: Vec<Route> = vec![
            (
                "/js/app.js",
                "text/javascript",
                bundle("// 번들", if inline { &data } else { "app.js.map" }).into(),
            ),
            ("/js/app.js.map", "application/json", source_map(false).into()),
            ("/src/total.ts", "text/plain; charset=utf-8", ORIGINAL.into()),
        ];
        // 불러오자마자 실행하므로, 새로고침한 뒤에는 소스맵을 기다려 줘야 멈출 수 있다.
        let html = "<script src=/js/app.js></script><script>first = total([{ n: 1 }])</script>";
        let (mut s, _) = Session::serve(html, routes).await;
        s.keys("4");
        // 목록은 1초마다 새로 고친다.
        for _ in 0..40 {
            s.idle(200).await;
            s.update(Msg::Tick);
            if s.app.sources.iter().any(|r| r.kind == "Source") {
                break;
            }
        }
        s.until("original", |app| app.sources.iter().any(|r| r.url.ends_with("/src/total.ts"))).await;
        s.keys("/total.ts<CR><CR>");
        s.until("code", |app| app.code().is_some_and(|c| c.text == ORIGINAL)).await;
        s.keys("jjb");
        s.until("breakpoint", |app| app.debugger.breakpoints.len() == 1).await;
        assert!(s.app.debugger.breakpoints[0].bound && s.app.debugger.breakpoints[0].line == 2);
        s.keys("2itotal([{ n: 3 }, { n: 4 }])<CR>");
        s.until("pause", |app| stopped(app) == Some(3)).await;
        assert!(s.app.badges()[0].contains("total.ts:3"), "{:?}", s.app.badges());
        s.keys("J");
        s.until("step", |app| stopped(app) == Some(4)).await;
        s.keys("J");
        s.until("the loop ends", |app| stopped(app) == Some(5)).await;
        s.keys("c");
        s.until("value", |app| app.console.iter().any(|e| e.text == "7")).await;

        s.keys("4r");
        s.until("pause while loading", |app| stopped(app) == Some(3) && variable(app, "items").is_some())
            .await;
        s.keys("b");
        s.keys("c");
        s.js_until("document.readyState + window.first", "complete1").await;
        assert!(s.app.debugger.breakpoints.is_empty());
        assert_eq!(s.js("total([{ n: 5 }])").await.unwrap(), "5");
        let error = s.js("total(null)").await.unwrap_err();
        assert!(s.app.debugger.map_stack(&error).contains("/src/total.ts:4:"), "{error}");
    }
}
