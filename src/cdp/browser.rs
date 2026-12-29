use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};

use super::client::{CdpEvent, Client, Connection};
use crate::shell::run::find_program;

const DEFAULT_PORT: u16 = 9222;
const REPLY: Duration = Duration::from_secs(5);
/// 사용자가 허용을 누를 때까지 기다리는 시간.
const PERMISSION: Duration = Duration::from_secs(120);
const START: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub id: String,
    pub title: String,
    pub url: String,
}

impl Target {
    fn from_json(v: &Value) -> Option<Target> {
        let text = |key: &str| v[key].as_str().map(String::from);
        Some(Target { id: text("targetId")?, title: text("title")?, url: text("url")? })
    }
}

/// 브라우저의 WebSocket 주소를 알아내는 곳.
#[derive(Clone, Debug, PartialEq)]
pub enum Endpoint {
    /// `--remote-debugging-port`로 연 포트. HTTP로 묻는다.
    Port(u16),
    /// 프로필 폴더의 `DevToolsActivePort` 파일. 설정 화면에서 원격 디버깅을 켠 브라우저는 HTTP에 답하지 않는다.
    Profile(PathBuf),
}

impl Endpoint {
    async fn connect(&self) -> anyhow::Result<Connection> {
        match self {
            Endpoint::Port(port) => {
                let body = http(*port, "/json/version").await?;
                let version: Value = serde_json::from_slice(&body).unwrap_or_default();
                let url = version["webSocketDebuggerUrl"].as_str().with_context(|| not_devtools(*port))?;
                let connection = timeout(REPLY, Connection::open(url)).await;
                connection.context("브라우저가 응답하지 않습니다")?.context("브라우저에 연결하지 못했습니다")
            }
            Endpoint::Profile(data) => {
                let (port, path) = active_port(data).context("브라우저의 원격 디버깅이 꺼져 있습니다")?;
                let url = format!("ws://127.0.0.1:{port}{path}");
                let connection = timeout(PERMISSION, Connection::open(&url)).await;
                connection.context("브라우저에서 허용을 누르지 않아 연결하지 못했습니다")?.map_err(|_| {
                    anyhow!("브라우저가 연결을 거절했거나 닫혔습니다. 다시 실행하고 허용을 누르세요")
                })
            }
        }
    }
}

struct Shared {
    endpoint: Endpoint,
    connection: Mutex<Connection>,
    watcher: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

/// 연결 하나로 모든 탭을 다룬다. 평소 쓰는 Chrome은 연결할 때마다 사용자에게 허용을 묻기 때문이다.
#[derive(Clone)]
pub struct Browser(Arc<Shared>);

impl Browser {
    pub async fn connect(endpoint: Endpoint) -> anyhow::Result<Browser> {
        let connection = Mutex::new(endpoint.connect().await?);
        Ok(Browser(Arc::new(Shared { endpoint, connection, watcher: OnceLock::new() })))
    }

    /// 끊어졌으면 다시 연결한다.
    async fn connection(&self) -> anyhow::Result<Connection> {
        let mut connection = self.0.connection.lock().await;
        if connection.is_closed() {
            *connection = self.0.endpoint.connect().await?;
            if let Some(watcher) = self.0.watcher.get() {
                connection.watch_targets(watcher.clone());
            }
        }
        Ok(connection.clone())
    }

    async fn send(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let connection = self.connection().await?;
        let reply = timeout(REPLY, connection.send(method, params)).await;
        reply.context("브라우저가 응답하지 않습니다")?.map_err(|e| anyhow!("{e}"))
    }

    /// 탭이 생기거나 바뀌거나 사라질 때마다 `on_change`를 부른다. 다시 연결해도 이어진다.
    pub async fn watch_tabs(&self, on_change: impl Fn() + Send + Sync + 'static) {
        let connection = self.0.connection.lock().await;
        if let Ok(()) = self.0.watcher.set(Arc::new(on_change)) {
            connection.watch_targets(self.0.watcher.get().unwrap().clone());
        }
    }

    pub async fn tabs(&self) -> anyhow::Result<Vec<Target>> {
        let reply = self.send("Target.getTargets", json!({})).await?;
        let list = reply["targetInfos"].as_array().into_iter().flatten();
        Ok(list
            .filter(|v| {
                v["type"] == "page" && !v["url"].as_str().unwrap_or_default().starts_with("devtools://")
            })
            .filter_map(Target::from_json)
            .collect())
    }

    pub async fn new_tab(&self, url: &str) -> anyhow::Result<Target> {
        let url = normalize_url(url);
        let reply = self.send("Target.createTarget", json!({ "url": url })).await?;
        let id = reply["targetId"].as_str().context("새 탭을 열지 못했습니다")?.into();
        Ok(Target { id, title: String::new(), url })
    }

    pub async fn attach(
        &self,
        target: &str,
        on_event: impl Fn(CdpEvent) + Send + Sync + 'static,
        on_close: impl FnOnce(String) + Send + 'static,
    ) -> anyhow::Result<Client> {
        let connection = self.connection().await?;
        let attached = timeout(REPLY, connection.attach(target, on_event, on_close)).await;
        attached.context("탭이 응답하지 않습니다")?.map_err(|e| anyhow!("탭에 연결하지 못했습니다: {e}"))
    }

    /// 브라우저에서 그 탭을 앞으로 가져온다. 아직 불러오지 않은 탭은 이때 불러온다.
    pub async fn show(&self, target: &str) {
        let _ = self.send("Target.activateTarget", json!({ "targetId": target })).await;
    }

    /// 방금 띄운 브라우저는 첫 탭이 조금 늦게 생긴다.
    async fn wait_for_tab(self) -> anyhow::Result<Browser> {
        let begin = Instant::now();
        while begin.elapsed() < START && self.tabs().await?.is_empty() {
            sleep(POLL).await;
        }
        Ok(self)
    }
}

/// `--remote-debugging-port`로 띄운 브라우저가 있으면 그것에, 없으면 평소 쓰는 브라우저에 연결한다.
pub async fn connect_any(notify: &impl Fn(&str)) -> anyhow::Result<Browser> {
    // Windows는 닫힌 포트에 연결할 때 2초쯤 걸리므로 짧게 끊는다.
    let opened = timeout(Duration::from_millis(500), Browser::connect(Endpoint::Port(DEFAULT_PORT))).await;
    match opened {
        Ok(Ok(browser)) => Ok(browser),
        _ => connect_usual(&installed(), notify).await,
    }
}

/// 평소 쓰는 브라우저에 연결한다. 원격 디버깅이 꺼져 있으면 켜는 방법을 알리고 켤 때까지 기다린다.
pub async fn connect_usual(browsers: &[Installed], notify: &impl Fn(&str)) -> anyhow::Result<Browser> {
    let mut started = false;
    let mut found = find_listening(browsers).await;
    if found.is_none()
        && let Some(browser) = browsers.iter().find(|b| b.allows_debugging())
    {
        notify(&format!("{}을 여는 중입니다", browser.name));
        spawn(&browser.program, &[])?;
        started = true;
        found = timeout(START, wait_until_listening(browsers)).await.ok();
    }
    let browser = match found {
        Some(browser) => browser,
        None => {
            let name = browsers.first().context("Chrome, Edge, Chromium을 찾을 수 없습니다")?.name;
            notify(&format!(
                "{name}의 원격 디버깅이 꺼져 있습니다. 한 번만 켜 두면 됩니다. (Chrome 144 이상)\n\
                 \n  1. {name} 주소창에 chrome://inspect/#remote-debugging 을 입력합니다.\
                 \n  2. \"Allow remote debugging for this browser instance\"를 켭니다.\n\
                 \n켜면 자동으로 이어집니다. 그만두려면 Ctrl-C를 누르세요.\
                 \n평소 쓰는 {name}과 분리해서 쓰려면 vdev --isolated로 실행하세요."
            ));
            wait_until_listening(browsers).await
        }
    };
    notify(&format!("{}에 연결합니다. {0}에 뜬 창에서 허용을 누르세요", browser.name));
    let connected = Browser::connect(Endpoint::Profile(browser.data.clone())).await?;
    if started { connected.wait_for_tab().await } else { Ok(connected) }
}

/// vdev 전용 프로필을 쓰는 브라우저에 연결한다. 떠 있지 않으면 띄운다.
pub async fn connect_isolated() -> anyhow::Result<Browser> {
    let data = match std::env::var_os("VDEV_PROFILE") {
        Some(path) => std::path::absolute(path)?,
        None => {
            std::env::home_dir().context("홈 폴더를 찾을 수 없습니다")?.join(".vdev").join("chrome-profile")
        }
    };
    if is_listening(&data).await {
        return Browser::connect(Endpoint::Profile(data)).await;
    }
    let program = find_browser().context("Chrome, Edge, Chromium을 찾을 수 없습니다")?;
    let profile = format!("--user-data-dir={}", data.display());
    let args = [
        "--remote-debugging-port=0",
        &profile,
        "--no-first-run",
        "--no-default-browser-check",
        "about:blank",
    ];
    spawn(&program, &args)?;
    let begin = Instant::now();
    while !is_listening(&data).await {
        if begin.elapsed() > START {
            bail!(
                "브라우저가 디버깅 포트를 열지 않았습니다. vdev 프로필로 열어 둔 브라우저 창이 있으면 모두 닫고 다시 실행하세요"
            );
        }
        sleep(POLL).await;
    }
    Browser::connect(Endpoint::Profile(data)).await?.wait_for_tab().await
}

fn spawn(program: &Path, args: &[&str]) -> anyhow::Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // vdev를 끝내는 Ctrl-C가 브라우저까지 닫지 않게 한다.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0000_0200);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.spawn().context("브라우저를 실행하지 못했습니다")?;
    Ok(())
}

/// `DevToolsActivePort`의 첫 줄은 포트, 둘째 줄은 WebSocket 경로다.
fn active_port(data: &Path) -> Option<(u16, String)> {
    let text = std::fs::read_to_string(data.join("DevToolsActivePort")).ok()?;
    let mut lines = text.lines();
    let port = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with('/').then(|| (port, path.into()))
}

/// 브라우저가 비정상 종료하면 파일만 남으므로 포트까지 확인한다.
async fn is_listening(data: &Path) -> bool {
    let Some((port, _)) = active_port(data) else { return false };
    let socket = timeout(Duration::from_millis(500), TcpStream::connect(("127.0.0.1", port))).await;
    matches!(socket, Ok(Ok(_)))
}

async fn find_listening(browsers: &[Installed]) -> Option<&Installed> {
    for browser in browsers {
        if is_listening(&browser.data).await {
            return Some(browser);
        }
    }
    None
}

async fn wait_until_listening(browsers: &[Installed]) -> &Installed {
    loop {
        if let Some(browser) = find_listening(browsers).await {
            return browser;
        }
        sleep(POLL).await;
    }
}

/// 설치된 브라우저와, 평소 쓰는 프로필이 있는 폴더.
#[derive(Clone, Debug)]
pub struct Installed {
    pub name: &'static str,
    pub program: PathBuf,
    pub data: PathBuf,
}

impl Installed {
    /// 전에 원격 디버깅을 켜 두었는지. 그렇다면 브라우저를 띄우기만 하면 연결할 수 있다.
    fn allows_debugging(&self) -> bool {
        let state = std::fs::read(self.data.join("Local State")).unwrap_or_default();
        let state: Value = serde_json::from_slice(&state).unwrap_or_default();
        state["devtools"]["remote_debugging"]["user-enabled"] == true
    }
}

pub fn installed() -> Vec<Installed> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        let bases: Vec<_> =
            ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"].into_iter().filter_map(var).collect();
        let list = [
            ("Chrome", "Google/Chrome", "chrome.exe"),
            ("Edge", "Microsoft/Edge", "msedge.exe"),
            ("Chromium", "Chromium", "chrome.exe"),
        ];
        let find = |(name, folder, file): (&'static str, &str, &str)| {
            let programs = bases.iter().map(|b| b.join(folder).join("Application").join(file));
            let data = var("LocalAppData")?.join(folder).join("User Data");
            Some(Installed { name, program: programs.into_iter().find(|p| p.is_file())?, data })
        };
        return list.into_iter().filter_map(find).collect();
    }
    let Some(home) = std::env::home_dir() else { return Vec::new() };
    if cfg!(target_os = "macos") {
        let list = [
            ("Chrome", "Google Chrome", "Google/Chrome"),
            ("Edge", "Microsoft Edge", "Microsoft Edge"),
            ("Chromium", "Chromium", "Chromium"),
        ];
        let find = |(name, app, data): (&'static str, &str, &str)| Installed {
            name,
            program: format!("/Applications/{app}.app/Contents/MacOS/{app}").into(),
            data: home.join("Library/Application Support").join(data),
        };
        return list.into_iter().map(find).filter(|b| b.program.is_file()).collect();
    }
    let config = var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let list = [
        ("Chrome", "google-chrome", "google-chrome"),
        ("Chrome", "google-chrome-stable", "google-chrome"),
        ("Edge", "microsoft-edge", "microsoft-edge"),
        ("Chromium", "chromium", "chromium"),
        ("Chromium", "chromium-browser", "chromium"),
    ];
    let find = |(name, program, data): (&'static str, &str, &str)| {
        Some(Installed { name, program: find_program(program)?, data: config.join(data) })
    };
    list.into_iter().filter_map(find).collect()
}

pub fn find_browser() -> Option<PathBuf> {
    Some(installed().into_iter().next()?.program)
}

pub fn normalize_url(url: &str) -> String {
    let local = url.strip_prefix(':').unwrap_or(url);
    if local.split('/').next().is_some_and(|port| port.parse::<u16>().is_ok()) {
        return format!("http://localhost:{local}");
    }
    let has_scheme = url.contains("://") || ["about:", "data:"].iter().any(|s| url.starts_with(s));
    if has_scheme { url.into() } else { format!("http://{url}") }
}

fn not_devtools(port: u16) -> String {
    format!("포트 {port}에서 응답한 프로그램이 Chrome DevTools가 아닙니다")
}

async fn http(port: u16, path: &str) -> anyhow::Result<Vec<u8>> {
    let request = async {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).await?;
        let head = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        socket.write_all(head.as_bytes()).await?;
        let mut response = Vec::new();
        loop {
            let done = socket.read_buf(&mut response).await? == 0;
            let split = response.windows(4).position(|w| w == b"\r\n\r\n").map(|n| n + 4);
            let length = split.and_then(|n| content_length(&response[..n]));
            if let Some(start) = split
                && (done || length.is_some_and(|len| response.len() >= start + len))
            {
                return Ok(response.split_off(start));
            }
            if done {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
        }
    };
    let result: Result<_, std::io::Error> =
        timeout(Duration::from_secs(5), request).await.unwrap_or(Err(std::io::ErrorKind::TimedOut.into()));
    result.with_context(|| format!("포트 {port}에서 브라우저를 찾지 못했습니다"))
}

fn content_length(head: &[u8]) -> Option<usize> {
    let head = String::from_utf8_lossy(head).to_lowercase();
    head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_browser_settings() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        let browser = Installed { name: "Chrome", program: "".into(), data: dir.path().into() };
        assert_eq!((active_port(dir.path()), browser.allows_debugging()), (None, false));

        write("DevToolsActivePort", "9222\n/devtools/browser/a-b");
        write("Local State", r#"{"devtools":{"remote_debugging":{"user-enabled":true}}}"#);
        assert_eq!(active_port(dir.path()), Some((9222, "/devtools/browser/a-b".into())));
        assert!(browser.allows_debugging());

        // 쓰는 도중에 읽은 파일.
        write("DevToolsActivePort", "9222\n");
        write("Local State", r#"{"devtools":{"rem"#);
        assert_eq!((active_port(dir.path()), browser.allows_debugging()), (None, false));
    }

    #[test]
    fn adds_missing_scheme() {
        for (input, want) in [
            ("localhost:3000", "http://localhost:3000"),
            ("example.com/a?b", "http://example.com/a?b"),
            ("https://example.com", "https://example.com"),
            ("about:blank", "about:blank"),
            ("3000", "http://localhost:3000"),
            (":3000/a", "http://localhost:3000/a"),
            ("99999", "http://99999"),
            ("data:text/html,hi", "data:text/html,hi"),
            ("--evil-flag", "http://--evil-flag"),
        ] {
            assert_eq!(normalize_url(input), want);
        }
    }
}
