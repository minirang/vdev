mod common;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Guarded, TestChrome};
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::timeout;
use vdev::cdp::browser::{Browser, Endpoint, Installed, connect_usual};
use vdev::cdp::client::{CdpError, Client};

type Events = Arc<Mutex<Vec<String>>>;

async fn connect(chrome: &TestChrome) -> (Client, Events, oneshot::Receiver<String>) {
    let browser = chrome.browser().await;
    let target = browser.new_tab("about:blank").await.unwrap();
    let events = Events::default();
    let (closed_tx, closed) = oneshot::channel();
    let sink = events.clone();
    let on_event = move |e: vdev::cdp::client::CdpEvent| sink.lock().unwrap().push(e.method);
    let on_close = move |reason: String| closed_tx.send(reason).unwrap();
    (browser.attach(&target.id, on_event, on_close).await.unwrap(), events, closed)
}

async fn eval(client: &Client, expression: &str) -> serde_json::Value {
    let params = json!({ "expression": expression, "returnByValue": true });
    client.send("Runtime.evaluate", params).await.unwrap()["result"]["value"].clone()
}

#[tokio::test]
async fn evaluates() {
    let chrome = TestChrome::shared();
    let (client, ..) = connect(&chrome).await;
    assert_eq!(eval(&client, "1+1").await, 2);
}

#[tokio::test]
async fn protocol_error() {
    let chrome = TestChrome::shared();
    let (client, ..) = connect(&chrome).await;
    let result = client.send("No.such", json!({})).await;
    assert!(matches!(&result, Err(CdpError::Protocol(m)) if m.contains("No.such")), "{result:?}");
}

#[tokio::test]
async fn events_precede_response() {
    let chrome = TestChrome::shared();
    let (client, events, _) = connect(&chrome).await;
    client.send("Runtime.enable", json!({})).await.unwrap();
    eval(&client, "console.log('x')").await;
    assert!(events.lock().unwrap().iter().any(|m| m == "Runtime.consoleAPICalled"));
}

#[tokio::test]
async fn replies_keep_their_place_among_events() {
    let chrome = TestChrome::shared();
    let (client, events, _) = connect(&chrome).await;
    client.send("Runtime.enable", json!({})).await.unwrap();
    events.lock().unwrap().clear();
    let script = "console.log(1); setTimeout(() => console.log(2)); 0";
    let sink = events.clone();
    client.call("Runtime.evaluate", json!({ "expression": script }), move |reply| {
        reply.unwrap();
        sink.lock().unwrap().push("reply".into());
    });
    let wait = async {
        while events.lock().unwrap().len() < 3 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(10), wait).await.unwrap();
    let log = "Runtime.consoleAPICalled";
    assert_eq!(*events.lock().unwrap(), [log, "reply", log]);
}

#[tokio::test]
async fn large_message() {
    let chrome = TestChrome::shared();
    let (client, ..) = connect(&chrome).await;
    let text = eval(&client, "'x'.repeat(20 * 1024 * 1024)").await;
    assert_eq!(text.as_str().unwrap().len(), 20 * 1024 * 1024);
    assert_eq!(eval(&client, "1+1").await, 2);
}

#[tokio::test]
async fn closing_the_tab_reports_and_fails_pending() {
    let chrome = TestChrome::shared();
    let (client, _, closed) = connect(&chrome).await;
    let pending = client.clone();
    let hang = tokio::spawn(async move {
        let params = json!({ "expression": "new Promise(() => {})", "awaitPromise": true });
        pending.send("Runtime.evaluate", params).await
    });
    eval(&client, "1").await;
    let _ = client.send("Page.close", json!({})).await;
    let wait = Duration::from_secs(10);
    assert!(timeout(wait, closed).await.unwrap().unwrap().contains("탭"));
    assert!(matches!(timeout(wait, hang).await.unwrap().unwrap(), Err(CdpError::Closed)));
    assert!(matches!(client.send("Runtime.enable", json!({})).await, Err(CdpError::Closed)));
}

#[tokio::test]
async fn own_close_fails_pending_quietly() {
    let chrome = TestChrome::shared();
    let (client, _, closed) = connect(&chrome).await;
    let pending = client.clone();
    let hang = tokio::spawn(async move {
        let params = json!({ "expression": "new Promise(() => {})", "awaitPromise": true });
        pending.send("Runtime.evaluate", params).await
    });
    eval(&client, "1").await;
    client.close();
    let result = timeout(Duration::from_secs(5), hang).await.unwrap().unwrap();
    assert!(matches!(result, Err(CdpError::Closed)));
    assert!(closed.await.is_err(), "on_close must not run");
}

#[tokio::test]
async fn tabs_share_a_connection_without_mixing() {
    let chrome = TestChrome::shared();
    let browser = chrome.browser().await;
    let mut tabs = Vec::new();
    for name in ["one", "two"] {
        let target = browser.new_tab("about:blank").await.unwrap();
        let events = Events::default();
        let sink = events.clone();
        let on_event = move |e: vdev::cdp::client::CdpEvent| {
            sink.lock().unwrap().push(e.params["args"][0]["value"].as_str().unwrap_or_default().into());
        };
        let (closed_tx, closed) = oneshot::channel::<String>();
        let on_close = move |reason| closed_tx.send(reason).unwrap();
        let client = browser.attach(&target.id, on_event, on_close).await.unwrap();
        client.send("Runtime.enable", json!({})).await.unwrap();
        eval(&client, &format!("console.log('{name}')")).await;
        tabs.push((client, events, closed));
    }
    let (second, second_events, _closed) = tabs.pop().unwrap();
    let (first, first_events, closed) = tabs.pop().unwrap();
    let logged = |events: &Events| {
        events.lock().unwrap().iter().filter(|e| !e.is_empty()).cloned().collect::<Vec<_>>()
    };
    assert_eq!((logged(&first_events), logged(&second_events)), (vec!["one".into()], vec!["two".into()]));

    let _ = first.send("Page.close", json!({})).await;
    timeout(Duration::from_secs(10), closed).await.unwrap().unwrap();
    assert_eq!(eval(&second, "1+1").await, 2, "other tabs stay connected");
}

#[tokio::test]
async fn no_browser() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = format!("{:#}", Browser::connect(Endpoint::Port(port)).await.err().unwrap());
    assert!(error.contains("브라우저를 찾지 못했습니다"), "{error}");
}

#[tokio::test]
async fn port_used_by_another_server() {
    let port = common::serve(vec![("/json/version", "text/html", b"<h1>hi</h1>".into())]).await;
    let error = format!("{:#}", Browser::connect(Endpoint::Port(port)).await.err().unwrap());
    assert!(error.contains("DevTools"), "{error}");
}

#[tokio::test]
async fn new_tabs_keep_the_url() {
    let chrome = TestChrome::shared();
    let browser = chrome.browser().await;
    let page =
        common::serve(vec![("/a%26b?q=%20", "text/html; charset=utf-8", "<title>한글</title>".into())]).await;
    let target = browser.new_tab(&format!("127.0.0.1:{page}/a%26b?q=%20#x y")).await.unwrap();
    let find = async {
        loop {
            let all = browser.tabs().await.unwrap();
            if let Some(t) = all.into_iter().find(|t| t.id == target.id && t.title == "한글") {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let found = timeout(Duration::from_secs(10), find).await.unwrap();
    assert_eq!(found.url, format!("http://127.0.0.1:{page}/a%26b?q=%20#x%20y"));
}

/// 평소 쓰는 Chrome에서 원격 디버깅을 켜고 허용을 누르는 과정.
#[tokio::test]
async fn waits_for_the_usual_browser_and_asks_once() {
    let chrome = TestChrome::shared();
    let guarded = Guarded::start(&chrome).await;
    let usual =
        Installed { name: "Chrome", program: "no-such-program".into(), data: guarded.profile.path().into() };
    let notices = Events::default();
    let sink = notices.clone();
    let connecting = tokio::spawn(async move {
        connect_usual(&[usual], &move |text: &str| sink.lock().unwrap().push(text.into())).await
    });
    let notice = async |part: &str| {
        let seen = async {
            while !notices.lock().unwrap().iter().any(|n| n.contains(part)) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(10), seen).await.unwrap_or_else(|_| panic!("no notice: {part}"));
    };

    notice("chrome://inspect/#remote-debugging").await;
    guarded.enable();
    notice("허용").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!connecting.is_finished());
    guarded.allow(true);
    let browser = timeout(Duration::from_secs(10), connecting).await.unwrap().unwrap().unwrap();

    for _ in 0..2 {
        let target = browser.new_tab("about:blank").await.unwrap();
        assert!(browser.tabs().await.unwrap().iter().any(|t| t.id == target.id));
        let client = browser.attach(&target.id, |_| {}, |_| {}).await.unwrap();
        assert_eq!(eval(&client, "1+1").await, 2);
    }
    assert_eq!(guarded.connections.load(Ordering::SeqCst), 1, "every connection asks for permission");
}

#[tokio::test]
async fn reconnects_after_losing_the_browser() {
    let chrome = TestChrome::shared();
    let guarded = Guarded::start(&chrome).await;
    guarded.enable();
    guarded.allow(true);
    let browser = Browser::connect(Endpoint::Profile(guarded.profile.path().into())).await.unwrap();
    let target = browser.new_tab("about:blank").await.unwrap();
    let (closed_tx, closed) = oneshot::channel::<String>();
    let on_close = move |reason| closed_tx.send(reason).unwrap();
    let client = browser.attach(&target.id, |_| {}, on_close).await.unwrap();

    guarded.allow(false);
    assert!(timeout(Duration::from_secs(10), closed).await.unwrap().unwrap().contains("연결"));
    assert!(matches!(client.send("Runtime.enable", json!({})).await, Err(CdpError::Closed)));
    guarded.allow(true);
    assert!(!browser.tabs().await.unwrap().is_empty());
}
