mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::TestChrome;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::timeout;
use vdev::cdp::browser::{launch, list_targets, new_tab};
use vdev::cdp::client::{CdpError, Client};

type Events = Arc<Mutex<Vec<String>>>;

async fn connect(chrome: &TestChrome) -> (Client, Events, oneshot::Receiver<String>) {
    let target = chrome.tab("about:blank").await;
    let events = Events::default();
    let (closed_tx, closed) = oneshot::channel();
    let sink = events.clone();
    let on_event = move |e: vdev::cdp::client::CdpEvent| sink.lock().unwrap().push(e.method);
    let on_close = move |reason| closed_tx.send(reason).unwrap();
    (Client::connect(&target.ws_url, on_event, on_close).await.unwrap(), events, closed)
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
async fn no_browser() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = format!("{:#}", list_targets(port).await.unwrap_err());
    assert!(error.contains("--launch"), "{error}");
}

#[tokio::test]
async fn port_used_by_another_server() {
    let port = common::serve(vec![("/json/list", "text/html", b"<h1>hi</h1>".into())]).await;
    let error = format!("{:#}", list_targets(port).await.unwrap_err());
    assert!(error.contains("DevTools"), "{error}");
}

#[tokio::test]
async fn launch_reuses_running_browser() {
    let chrome = TestChrome::shared();
    assert_eq!(launch(chrome.port, false).await.unwrap(), None);
    assert_eq!(launch(chrome.port, true).await.unwrap().unwrap().url, "about:blank");
}

#[tokio::test]
async fn new_tabs_keep_the_url() {
    let chrome = TestChrome::shared();
    let page =
        common::serve(vec![("/a%26b?q=%20", "text/html; charset=utf-8", "<title>한글</title>".into())]).await;
    let target = new_tab(chrome.port, &format!("127.0.0.1:{page}/a%26b?q=%20#x y")).await.unwrap();
    let find = async {
        loop {
            let all = list_targets(chrome.port).await.unwrap();
            if let Some(t) = all.into_iter().find(|t| t.id == target.id && t.title == "한글") {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let found = timeout(Duration::from_secs(10), find).await.unwrap();
    assert_eq!(found.url, format!("http://127.0.0.1:{page}/a%26b?q=%20#x%20y"));
}
