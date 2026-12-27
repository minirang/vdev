use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::shell::run::find_program;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub id: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
}

impl Target {
    fn from_json(v: &Value) -> Option<Target> {
        let text = |key: &str| v[key].as_str().map(String::from);
        Some(Target {
            id: text("id")?,
            title: text("title")?,
            url: text("url")?,
            ws_url: text("webSocketDebuggerUrl")?,
        })
    }
}

pub async fn list_targets(port: u16) -> anyhow::Result<Vec<Target>> {
    let body = http(port, "GET", "/json/list").await?;
    let list: Vec<Value> = serde_json::from_slice(&body).with_context(|| not_devtools(port))?;
    Ok(list
        .iter()
        .filter(|v| v["type"] == "page" && !v["url"].as_str().unwrap_or_default().starts_with("devtools://"))
        .filter_map(Target::from_json)
        .collect())
}

pub async fn new_tab(port: u16, url: &str) -> anyhow::Result<Target> {
    let mut path = String::from("/json/new?");
    for b in normalize_url(url).bytes() {
        if b.is_ascii_alphanumeric() || b":/.-_~".contains(&b) {
            path.push(b as char);
        } else {
            path.push_str(&format!("%{b:02X}"));
        }
    }
    let body = http(port, "PUT", &path).await?;
    let target = serde_json::from_slice(&body).ok().and_then(|v| Target::from_json(&v));
    target.with_context(|| not_devtools(port))
}

/// 브라우저가 떠 있지 않으면 띄운다. `blank`면 빈 탭을 준비해 돌려준다.
pub async fn launch(port: u16, blank: bool) -> anyhow::Result<Option<Target>> {
    if is_ready(port).await {
        return if blank { new_tab(port, "about:blank").await.map(Some) } else { Ok(None) };
    }

    let program = find_browser().context("Chrome, Edge, Chromium을 찾을 수 없습니다")?;
    let profile = match std::env::var_os("VDEV_PROFILE") {
        Some(path) => std::path::absolute(path)?,
        None => {
            std::env::home_dir().context("홈 폴더를 찾을 수 없습니다")?.join(".vdev").join("chrome-profile")
        }
    };
    let mut cmd = Command::new(program);
    cmd.arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // vdev를 끝내는 Ctrl-C가 브라우저까지 닫지 않게 한다.
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0000_0200);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.spawn().context("브라우저를 실행하지 못했습니다")?;

    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(15) {
        if is_ready(port).await {
            let targets = list_targets(port).await?;
            return Ok(targets.into_iter().find(|t| blank && t.url == "about:blank"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!(
        "브라우저가 포트 {port}를 열지 않았습니다. vdev 프로필로 열어 둔 브라우저 창이 있으면 모두 닫고 다시 실행하세요"
    )
}

/// Windows는 닫힌 포트에 연결할 때 2초쯤 걸리므로 짧게 끊는다.
async fn is_ready(port: u16) -> bool {
    let targets = timeout(Duration::from_millis(500), list_targets(port)).await;
    matches!(targets, Ok(Ok(targets)) if !targets.is_empty())
}

pub fn find_browser() -> Option<PathBuf> {
    if cfg!(windows) {
        let paths = [
            "Google/Chrome/Application/chrome.exe",
            "Microsoft/Edge/Application/msedge.exe",
            "Chromium/Application/chrome.exe",
        ];
        let bases = ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"];
        return paths
            .iter()
            .flat_map(|p| bases.iter().filter_map(move |b| Some(PathBuf::from(std::env::var_os(b)?).join(p))))
            .find(|p| p.is_file());
    }
    if cfg!(target_os = "macos") {
        return ["Google Chrome", "Microsoft Edge", "Chromium"]
            .iter()
            .map(|n| PathBuf::from(format!("/Applications/{n}.app/Contents/MacOS/{n}")))
            .find(|p| p.is_file());
    }
    ["google-chrome", "google-chrome-stable", "microsoft-edge", "chromium", "chromium-browser"]
        .into_iter()
        .find_map(find_program)
}

pub fn normalize_url(url: &str) -> String {
    let has_scheme = url.contains("://") || ["about:", "data:"].iter().any(|s| url.starts_with(s));
    if has_scheme { url.into() } else { format!("http://{url}") }
}

fn not_devtools(port: u16) -> String {
    format!("포트 {port}에서 응답한 프로그램이 Chrome DevTools가 아닙니다")
}

async fn http(port: u16, method: &str, path: &str) -> anyhow::Result<Vec<u8>> {
    let request = async {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).await?;
        let head = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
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
    result.with_context(|| {
        format!("포트 {port}에서 브라우저를 찾지 못했습니다. `vdev --launch`로 브라우저를 함께 실행하세요")
    })
}

fn content_length(head: &[u8]) -> Option<usize> {
    let head = String::from_utf8_lossy(head).to_lowercase();
    head.lines().find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_missing_scheme() {
        for (input, want) in [
            ("localhost:3000", "http://localhost:3000"),
            ("example.com/a?b", "http://example.com/a?b"),
            ("https://example.com", "https://example.com"),
            ("about:blank", "about:blank"),
            ("data:text/html,hi", "data:text/html,hi"),
            ("--evil-flag", "http://--evil-flag"),
        ] {
            assert_eq!(normalize_url(input), want);
        }
    }
}
