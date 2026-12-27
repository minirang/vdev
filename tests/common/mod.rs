#![allow(dead_code)]

use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vdev::cdp::browser::{Target, find_browser, new_tab};

/// 동시에 도는 테스트가 함께 쓰는 headless Chrome. 테스트마다 새 탭을 연다.
pub struct TestChrome {
    pub port: u16,
    child: Child,
    profile: Option<TempDir>,
}

static SHARED: Mutex<Weak<TestChrome>> = Mutex::new(Weak::new());

impl TestChrome {
    pub fn shared() -> Arc<TestChrome> {
        let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        shared.upgrade().unwrap_or_else(|| {
            let chrome = Arc::new(TestChrome::start());
            *shared = Arc::downgrade(&chrome);
            chrome
        })
    }

    fn start() -> TestChrome {
        let profile = tempfile::tempdir().unwrap();
        let child = Command::new(find_browser().expect("Chrome is required for these tests"))
            .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run"])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut chrome = TestChrome { port: 0, child, profile: Some(profile) };
        let file = chrome.profile.as_ref().unwrap().path().join("DevToolsActivePort");
        let begin = Instant::now();
        while chrome.port == 0 {
            assert!(begin.elapsed() < Duration::from_secs(30), "Chrome did not open its port");
            std::thread::sleep(Duration::from_millis(50));
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            chrome.port = text.lines().next().and_then(|l| l.parse().ok()).unwrap_or(0);
        }
        chrome
    }

    pub async fn tab(&self, url: &str) -> Target {
        new_tab(self.port, url).await.unwrap()
    }
}

impl Drop for TestChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let path = self.profile.take().unwrap().keep();
        // 렌더러가 파일을 놓을 때까지 잠시 걸린다.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&path).is_ok() || !path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub type Route = (&'static str, &'static str, Vec<u8>);

/// `(경로, content-type, 본문)`을 돌려주는 HTTP 서버. 모르는 경로는 404.
pub async fn serve(routes: Vec<Route>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let routes = routes.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    if socket.read_buf(&mut head).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let head = String::from_utf8_lossy(&head).into_owned();
                let path = head.split(' ').nth(1).unwrap_or_default();
                let found = routes.iter().find(|r| r.0 == path);
                let (status, kind, body) =
                    found.map_or(("404 Not Found", "text/plain", &b""[..]), |r| ("200 OK", r.1, &r.2[..]));
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(&[reply.as_bytes(), body].concat()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    port
}
