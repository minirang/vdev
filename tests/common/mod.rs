#![allow(dead_code)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::watch;
use vdev::cdp::browser::{Browser, Endpoint, Target, find_browser};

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

    pub fn start() -> TestChrome {
        TestChrome::start_in(tempfile::tempdir().unwrap(), &["--headless=new", "about:blank"])
    }

    pub fn start_in(profile: TempDir, args: &[&str]) -> TestChrome {
        let child = Command::new(find_browser().expect("Chrome is required for these tests"))
            .args(["--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check"])
            // 뒤에 있는 탭도 제 속도로 돌게 한다. 테스트의 탭은 대부분 뒤에 있다.
            .args(["--disable-background-timer-throttling", "--disable-renderer-backgrounding"])
            .arg("--disable-backgrounding-occluded-windows")
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .args(args)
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

    /// 창을 닫듯이 끝내서 열린 탭을 기억하게 하고, 프로필을 돌려준다.
    pub async fn quit(mut self) -> TempDir {
        let browser = self.browser().await;
        let id = browser.tabs().await.unwrap().remove(0).id;
        let client = browser.attach(&id, |_| {}, |_| {}).await.unwrap();
        let _ = client.send("Browser.close", serde_json::json!({})).await;
        self.child.wait().unwrap();
        let _ = std::fs::remove_file(self.profile().join("DevToolsActivePort"));
        self.profile.take().unwrap()
    }

    pub async fn tab(&self, url: &str) -> Target {
        self.browser().await.new_tab(url).await.unwrap()
    }

    pub async fn browser(&self) -> Browser {
        Browser::connect(Endpoint::Port(self.port)).await.unwrap()
    }

    pub fn profile(&self) -> &Path {
        self.profile.as_ref().unwrap().path()
    }

    pub async fn close_tab(&self, id: String) {
        let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let request =
            format!("GET /json/close/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let _ = socket.read(&mut [0; 256]).await;
    }
}

impl Drop for TestChrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let Some(profile) = self.profile.take() else { return };
        let path = profile.keep();
        // 렌더러가 파일을 놓을 때까지 잠시 걸린다.
        for _ in 0..40 {
            if std::fs::remove_dir_all(&path).is_ok() || !path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// 사용자가 원격 디버깅을 허용해 둔 평소 Chrome을 흉내 낸다. `/json`은 404이고,
/// 허용하기 전에는 WebSocket 요청에 답하지 않는다.
pub struct Guarded {
    pub profile: TempDir,
    pub connections: Arc<AtomicUsize>,
    allowed: watch::Sender<bool>,
    address: String,
}

impl Guarded {
    /// 아직 원격 디버깅을 켜지 않은 상태로 시작한다.
    pub async fn start(chrome: &TestChrome) -> Guarded {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let file = std::fs::read_to_string(chrome.profile().join("DevToolsActivePort")).unwrap();
        let path = file.lines().nth(1).unwrap();
        let address = format!("{}\n{path}", listener.local_addr().unwrap().port());
        let (allowed, permission) = watch::channel(false);
        let connections = Arc::new(AtomicUsize::new(0));
        let (count, port) = (connections.clone(), chrome.port);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (mut permission, count) = (permission.clone(), count.clone());
                tokio::spawn(async move {
                    let mut request = vec![0; 4096];
                    match socket.peek(&mut request).await {
                        Ok(n @ 1..) if request[..n].starts_with(b"GET /json") => {
                            let _ = socket.read(&mut request).await;
                            let reply = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";
                            let _ = socket.write_all(reply).await;
                            return;
                        }
                        Ok(1..) => {}
                        _ => return,
                    }
                    count.fetch_add(1, Ordering::SeqCst);
                    if permission.wait_for(|allowed| *allowed).await.is_err() {
                        return;
                    }
                    let mut chrome = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut socket, &mut chrome) => {}
                        _ = permission.wait_for(|allowed| !*allowed) => {}
                    }
                });
            }
        });
        Guarded { profile: tempfile::tempdir().unwrap(), connections, allowed, address }
    }

    pub fn enable(&self) {
        std::fs::write(self.profile.path().join("DevToolsActivePort"), &self.address).unwrap();
    }

    /// `false`면 열린 연결도 끊는다.
    pub fn allow(&self, allowed: bool) {
        self.allowed.send(allowed).unwrap();
    }
}

pub type Route = (&'static str, &'static str, Vec<u8>);

/// `(경로, content-type, 본문)`을 돌려주는 HTTP 서버. `/echo`는 요청 본문을 돌려주고, 모르는 경로는 404.
pub async fn serve(routes: Vec<Route>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let routes = routes.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let head_end = loop {
                    if let Some(n) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break n + 4;
                    }
                    if socket.read_buf(&mut request).await.unwrap_or(0) == 0 {
                        return;
                    }
                };
                let head = String::from_utf8_lossy(&request[..head_end]).to_lowercase();
                let length =
                    head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok());
                while request.len() < head_end + length.unwrap_or(0) {
                    if socket.read_buf(&mut request).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let path = head.split(' ').nth(1).unwrap_or_default();
                let found = routes.iter().find(|r| r.0.to_lowercase() == path);
                let (status, kind, body) = match found {
                    Some(r) => ("200 OK", r.1, &r.2[..]),
                    None if path.starts_with("/echo") => ("200 OK", "text/plain", &request[head_end..]),
                    None => ("404 Not Found", "text/plain", &b""[..]),
                };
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
