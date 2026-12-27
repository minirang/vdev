use std::collections::HashMap;

use serde_json::Value;

use super::ring::{MAX_ENTRIES, Ring};
use crate::shell::run::ShellKind;

pub type Headers = Vec<(String, String)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Pending,
    Done,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RequestEntry {
    /// 리다이렉트된 요청은 CDP id가 같으므로 따로 붙인 번호.
    pub serial: u64,
    pub id: String,
    pub method: String,
    pub url: String,
    pub kind: String,
    pub request_headers: Headers,
    pub post_data: Option<String>,
    pub has_post_data: bool,
    pub http_status: Option<u16>,
    pub mime: String,
    pub response_headers: Headers,
    pub size: Option<u64>,
    pub started: f64,
    pub finished: Option<f64>,
    pub state: Status,
    pub redirected: bool,
    /// 네트워크를 거치지 않고 캐시에서 왔다.
    pub cached: bool,
    has_extra_request: bool,
    has_extra_response: bool,
}

/// Network 탭의 종류 필터. 첫 번째는 전체다.
pub const FILTERS: [&str; 7] = ["전체", "Fetch/XHR", "문서", "CSS", "JS", "이미지", "기타"];

impl RequestEntry {
    pub fn matches(&self, filter: usize) -> bool {
        let group = match self.kind.as_str() {
            "Fetch" | "XHR" => 1,
            "Document" => 2,
            "Stylesheet" => 3,
            "Script" => 4,
            "Image" => 5,
            _ => 6,
        };
        filter == 0 || filter == group
    }

    pub fn millis(&self) -> Option<u64> {
        self.finished.map(|end| ((end - self.started) * 1000.0).round().max(0.0) as u64)
    }

    fn set_response(&mut self, response: &Value) {
        self.http_status = response["status"].as_u64().map(|s| s as u16);
        self.cached |= response["fromDiskCache"] == true || response["fromPrefetchCache"] == true;
        self.mime = response["mimeType"].as_str().unwrap_or_default().into();
        if !self.has_extra_response {
            self.response_headers = headers(&response["headers"]);
        }
    }
}

#[derive(Default)]
pub struct NetworkLog {
    entries: Ring<RequestEntry>,
    next_serial: u64,
    /// 쿠키까지 든 실제 요청 헤더. 요청 이벤트보다 먼저 올 수 있어서 따로 보관한다.
    early_headers: HashMap<String, Headers>,
}

impl NetworkLog {
    pub fn entries(&self) -> &Ring<RequestEntry> {
        &self.entries
    }

    pub fn find(&self, serial: u64) -> Option<&RequestEntry> {
        self.entries.iter().rev().find(|e| e.serial == serial)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.early_headers.clear();
    }

    /// 가장 오래된 요청을 버렸으면 `true`.
    pub fn apply(&mut self, method: &str, params: &Value) -> bool {
        let Some(id) = params["requestId"].as_str() else { return false };
        let time = params["timestamp"].as_f64();
        let latest = self.entries.iter_mut().rev().find(|e| e.id == id);
        match (method, latest) {
            ("Network.requestWillBeSent", latest) => {
                if let Some(previous) = latest
                    && params["redirectResponse"].is_object()
                {
                    previous.set_response(&params["redirectResponse"]);
                    previous.finished = time;
                    previous.state = Status::Done;
                    previous.redirected = true;
                }
                return self.push(id, params);
            }
            ("Network.requestWillBeSentExtraInfo", latest) => {
                let headers = headers(&params["headers"]);
                match latest.filter(|e| !e.has_extra_request) {
                    Some(entry) => {
                        entry.request_headers = headers;
                        entry.has_extra_request = true;
                    }
                    None => {
                        if self.early_headers.len() == MAX_ENTRIES {
                            self.early_headers.clear();
                        }
                        self.early_headers.insert(id.into(), headers);
                    }
                }
            }
            ("Network.responseReceivedExtraInfo", Some(entry)) => {
                entry.response_headers = headers(&params["headers"]);
                entry.has_extra_response = true;
            }
            ("Network.requestServedFromCache", Some(entry)) => entry.cached = true,
            ("Network.responseReceived", Some(entry)) => {
                entry.set_response(&params["response"]);
                if let Some(kind) = params["type"].as_str() {
                    entry.kind = kind.into();
                }
            }
            ("Network.loadingFinished", Some(entry)) => {
                entry.size = params["encodedDataLength"].as_f64().map(|n| n as u64);
                entry.finished = time;
                entry.state = Status::Done;
            }
            ("Network.loadingFailed", Some(entry)) => {
                entry.finished = time;
                entry.state = Status::Failed(params["errorText"].as_str().unwrap_or_default().into());
            }
            _ => {}
        }
        false
    }

    fn push(&mut self, id: &str, params: &Value) -> bool {
        let request = &params["request"];
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let early = self.early_headers.remove(id);
        self.next_serial += 1;
        self.entries.push(RequestEntry {
            serial: self.next_serial,
            id: id.into(),
            method: text(&request["method"]),
            url: text(&request["url"]) + request["urlFragment"].as_str().unwrap_or_default(),
            kind: text(&params["type"]),
            has_extra_request: early.is_some(),
            request_headers: early.unwrap_or_else(|| headers(&request["headers"])),
            post_data: request["postData"].as_str().map(String::from),
            has_post_data: request["hasPostData"] == true,
            started: params["timestamp"].as_f64().unwrap_or_default(),
            ..RequestEntry::default()
        })
    }
}

fn headers(json: &Value) -> Headers {
    let pairs = json.as_object().into_iter().flatten();
    pairs.map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().into())).collect()
}

/// 제어 문자가 든 요청은 거절한다. 붙여넣는 순간 터미널이 키 입력으로 해석할 수 있다.
pub fn to_curl(request: &RequestEntry, shell: ShellKind) -> Result<String, String> {
    let headers = request.request_headers.iter().flat_map(|(name, value)| [name, value]);
    let mut parts = headers.chain(&request.post_data).chain([&request.url, &request.method]);
    if parts.any(|p| p.chars().any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))) {
        return Err("요청에 제어 문자가 들어 있어서 curl 명령으로 만들 수 없습니다".into());
    }
    let quote = |s: &str| match shell {
        // 5.1은 외부 프로그램에 넘기는 큰따옴표를 이스케이프하지 않는다.
        ShellKind::WindowsPowerShell => shell.quote(&escape_quotes(s)),
        _ => shell.quote(s),
    };
    // Windows PowerShell의 curl은 Invoke-WebRequest의 별칭이다.
    let program = if cfg!(windows) && shell.is_powershell() { "curl.exe" } else { "curl" };
    let mut out = format!("{program} {} --compressed --globoff", quote(&request.url));
    match request.method.as_str() {
        "GET" => {}
        "HEAD" => out.push_str(" --head"),
        method if method.bytes().all(|b| b.is_ascii_alphanumeric()) => out.push_str(&format!(" -X {method}")),
        // 메서드 이름에는 백틱이나 `|`도 쓸 수 있다.
        method => out.push_str(&format!(" -X {}", quote(method))),
    }
    for (name, value) in &request.request_headers {
        let automatic = ["accept-encoding", "content-length", "host"];
        if name.starts_with(':') || automatic.contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let header = if value.is_empty() { format!("{name};") } else { format!("{name}: {value}") };
        out.push_str(&format!(" -H {}", quote(&header)));
    }
    let Some(body) = &request.post_data else { return Ok(out) };
    // Windows의 curl.exe는 인자를 시스템 코드페이지로 바꿔 읽어서 한글이 깨진다.
    if cfg!(windows) && !body.is_ascii() {
        if serde_json::from_str::<Value>(body).is_err() {
            let body = shell.quote(body);
            let input = match shell {
                _ if !shell.is_powershell() => format!("printf %s {body}"),
                _ => format!("$OutputEncoding=[Text.UTF8Encoding]::new($false); {body}"),
            };
            return Ok(format!("{input} | {out} --data-binary '@-'"));
        }
        out.push_str(&format!(" --data-raw {}", quote(&escape_non_ascii(body))));
    } else {
        out.push_str(&format!(" --data-raw {}", quote(body)));
    }
    Ok(out)
}

/// JSON에서 ASCII가 아닌 글자는 문자열 안에만 있으므로 `\uXXXX`로 바꿔도 뜻이 같다.
fn escape_non_ascii(json: &str) -> String {
    let mut out = String::new();
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            c.encode_utf16(&mut [0; 2]).iter().for_each(|unit| out.push_str(&format!("\\u{unit:04x}")));
        }
    }
    out
}

/// 큰따옴표와 그 앞에 이어진 역슬래시를 C 런타임 규칙대로 이스케이프한다.
/// 공백이 있으면 5.1이 전체를 큰따옴표로 감싸므로, 끝의 역슬래시가 그 따옴표를 삼키지 않게 한다.
fn escape_quotes(s: &str) -> String {
    let mut out = String::new();
    let mut backslashes = 0;
    for c in s.chars() {
        if c == '"' {
            out.push_str(&"\\".repeat(backslashes + 1));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        out.push(c);
    }
    if s.contains(char::is_whitespace) {
        out.push_str(&"\\".repeat(backslashes));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sent(id: &str, url: &str) -> Value {
        json!({ "requestId": id, "type": "Fetch", "timestamp": 10.0,
            "request": { "url": url, "method": "GET", "headers": { "Accept": "*/*" } } })
    }

    fn response(status: u16) -> Value {
        json!({ "status": status, "mimeType": "application/json", "headers": { "Content-Type": "application/json" } })
    }

    fn log(events: &[(&str, Value)]) -> NetworkLog {
        let mut log = NetworkLog::default();
        for (method, params) in events {
            assert!(!log.apply(&format!("Network.{method}"), params));
        }
        log
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers.iter().find(|h| h.0 == name).map(|h| h.1.as_str())
    }

    #[test]
    fn tracks_request_lifecycle() {
        let log = log(&[
            ("requestWillBeSent", sent("1", "http://a/ok")),
            ("requestWillBeSent", sent("2", "http://a/bad")),
            ("requestWillBeSent", sent("3", "http://a/wait")),
            ("responseReceived", json!({ "requestId": "1", "type": "XHR", "response": response(200) })),
            ("loadingFinished", json!({ "requestId": "1", "timestamp": 10.25, "encodedDataLength": 1234 })),
            ("loadingFailed", json!({ "requestId": "2", "timestamp": 10.5, "errorText": "net::ERR_FAILED" })),
            ("loadingFinished", json!({ "requestId": "unknown", "timestamp": 1.0 })),
        ]);
        let entry = |n| log.entries().get(n).unwrap();
        assert_eq!(
            (entry(0).state.clone(), entry(0).http_status, entry(0).size),
            (Status::Done, Some(200), Some(1234))
        );
        assert_eq!((entry(0).mime.as_str(), entry(0).kind.as_str()), ("application/json", "XHR"));
        assert_eq!(entry(0).millis(), Some(250));
        assert_eq!(entry(1).state, Status::Failed("net::ERR_FAILED".into()));
        assert_eq!((entry(2).state.clone(), entry(2).millis()), (Status::Pending, None));
    }

    #[test]
    fn knows_cached_responses() {
        let mut from_disk = response(200);
        from_disk["fromDiskCache"] = true.into();
        let log = log(&[
            ("requestWillBeSent", sent("1", "http://a/1")),
            ("requestWillBeSent", sent("2", "http://a/2")),
            ("requestWillBeSent", sent("3", "http://a/3")),
            ("requestServedFromCache", json!({ "requestId": "1" })),
            ("responseReceived", json!({ "requestId": "1", "response": response(200) })),
            ("responseReceived", json!({ "requestId": "2", "response": from_disk })),
            ("responseReceived", json!({ "requestId": "3", "response": response(200) })),
        ]);
        assert_eq!(log.entries().iter().map(|e| e.cached).collect::<Vec<_>>(), [true, true, false]);
    }

    #[test]
    fn redirect_makes_two_entries() {
        let mut second = sent("1", "http://a/new");
        second["redirectResponse"] = response(302);
        second["timestamp"] = 11.0.into();
        let log = log(&[
            ("requestWillBeSent", sent("1", "http://a/old")),
            ("requestWillBeSentExtraInfo", json!({ "requestId": "1", "headers": { "Cookie": "a=1" } })),
            ("requestWillBeSentExtraInfo", json!({ "requestId": "1", "headers": { "Cookie": "a=2" } })),
            ("requestWillBeSent", second),
            ("responseReceived", json!({ "requestId": "1", "type": "Document", "response": response(200) })),
        ]);
        let summary: Vec<_> = log
            .entries()
            .iter()
            .map(|e| (e.url.as_str(), e.http_status, header(&e.request_headers, "Cookie"), e.millis()))
            .collect();
        assert_eq!(
            summary,
            [
                ("http://a/old", Some(302), Some("a=1"), Some(1000)),
                ("http://a/new", Some(200), Some("a=2"), None)
            ]
        );
    }

    #[test]
    fn extra_info_in_any_order() {
        let log = log(&[
            ("requestWillBeSentExtraInfo", json!({ "requestId": "1", "headers": { "Cookie": "a=1" } })),
            ("requestWillBeSent", sent("1", "http://a/")),
            ("responseReceivedExtraInfo", json!({ "requestId": "1", "headers": { "Set-Cookie": "b=2" } })),
            ("responseReceived", json!({ "requestId": "1", "type": "Fetch", "response": response(200) })),
        ]);
        let entry = log.entries().get(0).unwrap();
        assert_eq!(header(&entry.request_headers, "Cookie"), Some("a=1"));
        assert_eq!(header(&entry.response_headers, "Set-Cookie"), Some("b=2"));
    }

    fn post(body: &str) -> RequestEntry {
        let headers = json!({ ":authority": "a", "Content-Length": "4", "Accept-Encoding": "br", "Host": "a",
            "X-Empty": "", "X-A": "1" });
        let request =
            json!({ "url": "http://a/[x]?q='", "method": "POST", "headers": headers, "postData": body });
        let log =
            log(&[("requestWillBeSent", json!({ "requestId": "1", "timestamp": 1.0, "request": request }))]);
        log.entries().get(0).unwrap().clone()
    }

    #[test]
    fn curl_posix() {
        assert_eq!(
            to_curl(&post("it's @a"), ShellKind::Posix).unwrap(),
            "curl 'http://a/[x]?q='\\''' --compressed --globoff -X POST -H 'X-A: 1' -H 'X-Empty;' --data-raw 'it'\\''s @a'"
        );
        let mut head = post("");
        (head.method, head.post_data) = ("HEAD".into(), None);
        let command = to_curl(&head, ShellKind::Posix).unwrap();
        assert!(command.contains(" --head ") && !command.contains("-X"), "{command}");
        head.method = "GET".into();
        assert!(!to_curl(&head, ShellKind::Posix).unwrap().contains("-X"));
    }

    /// Windows의 curl.exe는 인자를 시스템 코드페이지로 바꿔 읽는다.
    #[cfg(windows)]
    #[test]
    fn curl_keeps_korean_bodies() {
        let command = to_curl(&post(r#"{"a":"한 😀"}"#), ShellKind::Pwsh).unwrap();
        assert!(command.ends_with(r#"--data-raw '{"a":"\ud55c \ud83d\ude00"}'"#), "{command}");
        let command = to_curl(&post("it's 한글"), ShellKind::Posix).unwrap();
        assert!(command.starts_with(r"printf %s 'it'\''s 한글' | curl '"), "{command}");
        assert!(command.ends_with(" --data-binary '@-'"), "{command}");
        let command = to_curl(&post("\"한글\" x"), ShellKind::WindowsPowerShell).unwrap();
        let start = "$OutputEncoding=[Text.UTF8Encoding]::new($false); '\"한글\" x' | curl.exe '";
        assert!(command.starts_with(start), "{command}");
    }

    #[test]
    fn curl_doubles_trailing_backslashes_for_powershell_5() {
        let mut request = post(r"a b\\");
        request.request_headers = vec![("X-A".into(), r"a\".into())];
        let command = to_curl(&request, ShellKind::WindowsPowerShell).unwrap();
        assert!(command.contains(r"-H 'X-A: a\\' --data-raw 'a b\\\\'"), "{command}");
        request.post_data = Some(r"ab\".into());
        assert!(to_curl(&request, ShellKind::WindowsPowerShell).unwrap().ends_with(r"'ab\'"));
    }

    #[test]
    fn curl_refuses_control_characters() {
        for hostile in ["a\x03b", "a\x1b[201~b", "a\u{9b}b", "a\0"] {
            assert!(to_curl(&post(hostile), ShellKind::Posix).is_err(), "{hostile:?}");
        }
        assert!(to_curl(&post("a\r\n\tb"), ShellKind::Posix).is_ok());
    }

    #[test]
    fn curl_quotes_hostile_methods() {
        let mut request = post("");
        request.method = "`id`|x'".into();
        let command = to_curl(&request, ShellKind::Posix).unwrap();
        assert!(command.contains(r" -X '`id`|x'\''' "), "{command}");
    }

    #[test]
    fn curl_powershell() {
        let program = if cfg!(windows) { "curl.exe" } else { "curl" };
        let command = to_curl(&post("it's ;calc \\\"q\""), ShellKind::Pwsh).unwrap();
        assert!(command.starts_with(&format!("{program} 'http://a/[x]?q=''' ")), "{command}");
        assert!(command.ends_with("--data-raw 'it''s ;calc \\\"q\"'"), "{command}");
        let command = to_curl(&post("\\\"q\" \\"), ShellKind::WindowsPowerShell).unwrap();
        assert!(command.ends_with("--data-raw '\\\\\\\"q\\\" \\\\'"), "{command}");
    }
}
