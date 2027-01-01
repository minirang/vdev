//! Sources, Application, Performance에 보여 줄 데이터.

use serde_json::{Value, json};

use crate::text::{human_size, origin};

/// 페이지가 읽어 온 파일.
#[derive(Clone, Debug, PartialEq)]
pub struct Resource {
    pub frame: String,
    pub url: String,
    pub kind: String,
    pub size: u64,
}

/// `Page.getResourceTree` 응답에서 내용을 볼 수 있는 파일만 뽑는다.
pub fn resources(tree: &Value) -> Vec<Resource> {
    let mut out: Vec<Resource> = Vec::new();
    let mut frames = vec![&tree["frameTree"]];
    while let Some(node) = frames.pop() {
        let frame = &node["frame"];
        let mut add = |url: &Value, kind: &str, size: &Value| {
            let url = url.as_str().unwrap_or_default();
            if url.contains("://") && !out.iter().any(|r| r.url == url) {
                let frame = frame["id"].as_str().unwrap_or_default().into();
                let size = size.as_f64().unwrap_or_default() as u64;
                out.push(Resource { frame, url: url.into(), kind: kind.into(), size });
            }
        };
        add(&frame["url"], "Document", &Value::Null);
        for r in list(&node["resources"]) {
            let kind = r["type"].as_str().unwrap_or_default();
            if matches!(kind, "Script" | "Stylesheet" | "Document") && r["failed"] != true {
                add(&r["url"], kind, &r["contentSize"]);
            }
        }
        frames.extend(list(&node["childFrames"]).iter().rev());
    }
    sort_resources(&mut out);
    out
}

/// 문서, 직접 쓴 원본, 스크립트, 스타일시트, 라이브러리의 원본 순서.
pub fn sort_resources(list: &mut [Resource]) {
    let order = |r: &Resource| match r.kind.as_str() {
        "Source" if r.url.contains("/node_modules/") || r.url.contains("/webpack/") => 4,
        kind => ["Document", "Source", "Script", "Stylesheet"].iter().position(|k| *k == kind).unwrap_or(5),
    };
    list.sort_by_key(order);
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Area {
    Local,
    Session,
    Cookies,
}

impl Area {
    pub const ALL: [Area; 3] = [Area::Local, Area::Session, Area::Cookies];

    pub fn name(self) -> &'static str {
        match self {
            Area::Local => "Local Storage",
            Area::Session => "Session Storage",
            Area::Cookies => "Cookies",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StorageItem {
    pub area: Area,
    pub key: String,
    pub value: String,
    /// 쿠키의 도메인과 경로. 지울 때 필요하다.
    pub scope: Option<(String, String)>,
    pub flags: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StorageRow {
    Header(Area, usize),
    Item(StorageItem),
}

pub fn storage_rows(local: &Value, session: &Value, cookies: &Value) -> Vec<StorageRow> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let entries = |area: Area, result: &Value| -> Vec<StorageItem> {
        let pairs = list(&result["entries"]).iter();
        let mut items: Vec<_> = pairs
            .map(|e| StorageItem {
                area,
                key: text(&e[0]),
                value: text(&e[1]),
                scope: None,
                flags: String::new(),
            })
            .collect();
        items.sort_by(|a, b| a.key.cmp(&b.key));
        items
    };
    let cookie = |c: &Value| {
        let mut flags = vec![text(&c["domain"]) + &text(&c["path"])];
        flags.extend((c["httpOnly"] == true).then(|| "HttpOnly".into()));
        flags.extend((c["secure"] == true).then(|| "Secure".into()));
        flags.extend(c["sameSite"].as_str().map(|s| format!("SameSite={s}")));
        flags.extend((c["session"] == true).then(|| "세션".into()));
        StorageItem {
            area: Area::Cookies,
            key: text(&c["name"]),
            value: text(&c["value"]),
            scope: Some((text(&c["domain"]), text(&c["path"]))),
            flags: flags.join(" "),
        }
    };
    let groups = [
        entries(Area::Local, local),
        entries(Area::Session, session),
        list(&cookies["cookies"]).iter().map(cookie).collect(),
    ];
    let rows = Area::ALL.into_iter().zip(groups);
    rows.flat_map(|(area, items)| {
        [StorageRow::Header(area, items.len())].into_iter().chain(items.into_iter().map(StorageRow::Item))
    })
    .collect()
}

/// 편집기에 띄울 쿠키. `Set-Cookie` 헤더의 속성을 한 줄에 하나씩 적는다.
pub fn cookie_text(cookie: &Value, now: f64) -> String {
    let text = |key: &str| cookie[key].as_str().unwrap_or_default();
    let mut lines = vec![format!("{}={}", text("name"), text("value"))];
    // 점으로 시작하지 않으면 그 호스트에만 보내는 쿠키다.
    lines.extend(text("domain").starts_with('.').then(|| format!("Domain={}", text("domain"))));
    lines.push(format!("Path={}", text("path")));
    let expires = cookie["expires"].as_f64().filter(|_| cookie["session"] != true);
    lines.extend(expires.map(|at| format!("Max-Age={}", (at - now).round())));
    lines.extend((cookie["httpOnly"] == true).then(|| "HttpOnly".into()));
    lines.extend((cookie["secure"] == true).then(|| "Secure".into()));
    lines.extend(cookie["sameSite"].as_str().map(|s| format!("SameSite={s}")));
    lines.join("\n")
}

/// `cookie_text` 형식을 `Network.setCookie`의 인자로 바꾼다. 적을 수 없는 속성은 `old`에서 가져온다.
pub fn parse_cookie(text: &str, original: &str, old: &Value, page: &str, now: f64) -> Result<Value, String> {
    let mut parts = text.split(['\n', ';']).map(str::trim).filter(|p| !p.is_empty());
    let (name, value) = parts.next().and_then(|p| p.split_once('=')).ok_or("첫 줄에 이름=값을 적으세요")?;
    let mut cookie = json!({ "name": name.trim(), "value": value.trim(), "path": "/", "secure": false, "httpOnly": false });
    for key in ["priority", "sourceScheme", "sourcePort", "partitionKey"] {
        if !old[key].is_null() {
            cookie[key] = old[key].clone();
        }
    }
    for part in parts {
        let (key, value) = part.split_once('=').map_or((part, ""), |(k, v)| (k.trim(), v.trim()));
        match key.to_ascii_lowercase().as_str() {
            "path" => cookie["path"] = value.into(),
            "domain" if !value.is_empty() => cookie["domain"] = value.into(),
            "httponly" => cookie["httpOnly"] = true.into(),
            "secure" => cookie["secure"] = true.into(),
            // 고치지 않았으면 만료 시각이 밀리지 않게 원래 값을 쓴다.
            "max-age" if original.lines().any(|l| l == part) => cookie["expires"] = old["expires"].clone(),
            "max-age" => {
                let seconds: f64 = value.parse().map_err(|_| "Max-Age에는 초를 숫자로 적으세요")?;
                cookie["expires"] = (now + seconds).into();
            }
            "samesite" => {
                let known = ["Strict", "Lax", "None"].into_iter().find(|k| k.eq_ignore_ascii_case(value));
                cookie["sameSite"] = known.ok_or("SameSite에는 Strict, Lax, None 중 하나를 적으세요")?.into();
            }
            _ => return Err(format!("모르는 속성입니다: {key}")),
        }
    }
    if cookie["domain"].is_null() {
        let page = origin(page);
        let host = page.split_once("://").map_or("", |(_, host)| host);
        let host =
            host.rsplit_once(':').filter(|(_, port)| port.parse::<u16>().is_ok()).map_or(host, |h| h.0);
        let host = old["domain"].as_str().map_or(host, |d| d.trim_start_matches('.'));
        let scheme = if cookie["secure"] == true { "https" } else { "http" };
        cookie["url"] = format!("{scheme}://{host}/").into();
    }
    Ok(cookie)
}

/// 고친 쿠키가 원래 쿠키를 덮어쓰지 않아서 원래 것을 지워야 하는지.
pub fn cookie_moved(old: &Value, new: &Value) -> bool {
    let old_domain = old["domain"].as_str().unwrap_or_default();
    let same_domain = match new["domain"].as_str() {
        Some(domain) => old_domain.strip_prefix('.') == Some(domain.trim_start_matches('.')),
        None => !old_domain.starts_with('.'),
    };
    !old.is_null() && (old["name"] != new["name"] || old["path"] != new["path"] || !same_domain)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rating {
    None,
    Good,
    Fair,
    Poor,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricRow {
    pub name: &'static str,
    pub value: String,
    pub rating: Rating,
    pub history: Vec<f64>,
}

const HISTORY: usize = 40;

/// 1초마다 받은 측정값. CPU처럼 누적값으로 오는 것은 이전 값과의 차이로 구한다.
#[derive(Default)]
pub struct Metrics {
    vitals: Value,
    last: Value,
    cpu: Vec<f64>,
    heap: Vec<f64>,
}

impl Metrics {
    pub fn push(&mut self, metrics: &Value, vitals: Value) {
        let now: serde_json::Map<String, Value> = list(&metrics["metrics"])
            .iter()
            .filter_map(|m| Some((m["name"].as_str()?.to_string(), m["value"].clone())))
            .collect();
        let now = Value::Object(now);
        let delta = |key: &str| Some(now[key].as_f64()? - self.last[key].as_f64()?);
        if let (Some(task), Some(time)) = (delta("TaskDuration"), delta("Timestamp"))
            && time > 0.0
        {
            keep(&mut self.cpu, (task / time * 100.0).clamp(0.0, 100.0));
        }
        if let Some(heap) = now["JSHeapUsedSize"].as_f64() {
            keep(&mut self.heap, heap);
        }
        self.last = now;
        if vitals.is_object() {
            self.vitals = vitals;
        }
    }

    pub fn rows(&self) -> Vec<MetricRow> {
        if self.last.is_null() {
            return vec![];
        }
        let ms = |name, key: &str, good: f64, poor: f64| {
            let value = self.vitals[key].as_f64().filter(|v| *v > 0.0);
            let text = value.map_or("-".into(), |v| format!("{} ms", v.round()));
            row(name, text, value.map_or(Rating::None, |v| rate(v, good, poor)))
        };
        let shift = self.vitals["cls"].as_f64();
        let count =
            |name, key: &str| row(name, self.last[key].as_f64().unwrap_or(0.0).to_string(), Rating::None);
        let cpu = self.cpu.last().copied();
        let heap = self.heap.last().copied().unwrap_or(0.0);
        vec![
            ms("LCP  가장 큰 내용 표시", "lcp", 2500.0, 4000.0),
            row(
                "CLS  화면 밀림",
                shift.map_or("-".into(), |v| format!("{v:.3}")),
                shift.map_or(Rating::None, |v| rate(v, 0.1, 0.25)),
            ),
            ms("FCP  첫 내용 표시", "fcp", 1800.0, 3000.0),
            ms("TTFB 첫 바이트", "ttfb", 800.0, 1800.0),
            ms("DOMContentLoaded", "dcl", f64::MAX, f64::MAX),
            ms("Load", "load", f64::MAX, f64::MAX),
            MetricRow {
                history: self.cpu.clone(),
                ..row("CPU 사용률", cpu.map_or("-".into(), |v| format!("{v:.0}%")), Rating::None)
            },
            MetricRow { history: self.heap.clone(), ..row("JS 힙", human_size(heap as u64), Rating::None) },
            count("DOM 노드", "Nodes"),
            count("이벤트 리스너", "JSEventListeners"),
            count("프레임", "Frames"),
            count("레이아웃 횟수", "LayoutCount"),
            count("스타일 재계산 횟수", "RecalcStyleCount"),
        ]
    }
}

fn row(name: &'static str, value: String, rating: Rating) -> MetricRow {
    MetricRow { name, value, rating, history: vec![] }
}

/// 기준이 `f64::MAX`면 평가하지 않는다.
fn rate(value: f64, good: f64, poor: f64) -> Rating {
    match value {
        _ if good == f64::MAX => Rating::None,
        v if v <= good => Rating::Good,
        v if v <= poor => Rating::Fair,
        _ => Rating::Poor,
    }
}

fn keep(history: &mut Vec<f64>, value: f64) {
    if history.len() == HISTORY {
        history.remove(0);
    }
    history.push(value);
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_cookies() {
        let old = json!({ "name": "sid", "value": "a=b", "domain": ".x.com", "path": "/p", "expires": 160.4,
            "session": false, "httpOnly": true, "secure": true, "sameSite": "Lax", "priority": "High" });
        let text = cookie_text(&old, 100.0);
        assert_eq!(text, "sid=a=b\nDomain=.x.com\nPath=/p\nMax-Age=60\nHttpOnly\nSecure\nSameSite=Lax");
        let read = |changed: &str| parse_cookie(changed, &text, &old, "http://x.com:80/q", 200.0);
        let new = read(&text).unwrap();
        for key in
            ["name", "value", "domain", "path", "expires", "httpOnly", "secure", "sameSite", "priority"]
        {
            assert_eq!(new[key], old[key], "{key}");
        }
        assert!(!cookie_moved(&old, &new));
        assert!(cookie_moved(&old, &read("sid=1; path=/p").unwrap()), "it is a host-only cookie now");
        assert_eq!(read("n=1; max-age=5; samesite=strict").unwrap()["expires"], 205.0);
        for wrong in ["", "x", "a=1\nBad", "a=1\nMax-Age=x", "a=1\nSameSite=x"] {
            assert!(read(wrong).is_err(), "{wrong}");
        }
        let new = parse_cookie("n=1;Secure", "", &Value::Null, "http://localhost:3000/a", 0.0).unwrap();
        assert_eq!((&new["url"], &new["path"]), (&json!("https://localhost/"), &json!("/")));
        assert!(!cookie_moved(&Value::Null, &new));
    }

    #[test]
    fn lists_readable_resources_of_every_frame() {
        let child = json!({ "frame": { "id": "c", "url": "http://b/frame" }, "resources": [] });
        let tree = json!({ "frameTree": { "frame": { "id": "m", "url": "http://a/" }, "childFrames": [child], "resources": [
            { "url": "http://a/a.css", "type": "Stylesheet", "contentSize": 5 },
            { "url": "http://a/a.js", "type": "Script", "contentSize": 9 },
            { "url": "http://a/a.js", "type": "Script", "contentSize": 9 },
            { "url": "http://a/x.js", "type": "Script", "failed": true },
            { "url": "http://a/a.png", "type": "Image" }] } });
        let found: Vec<_> = resources(&tree).into_iter().map(|r| (r.frame, r.url, r.size)).collect();
        let want = [
            ("m", "http://a/", 0),
            ("c", "http://b/frame", 0),
            ("m", "http://a/a.js", 9),
            ("m", "http://a/a.css", 5),
        ];
        assert_eq!(found, want.map(|(f, u, s)| (f.to_string(), u.to_string(), s)));
    }

    #[test]
    fn groups_storage() {
        let cookies = json!({ "cookies": [{ "name": "sid", "value": "x", "domain": "a", "path": "/", "httpOnly": true, "session": true }] });
        let rows = storage_rows(&json!({ "entries": [["b", "2"], ["a", "1"]] }), &Value::Null, &cookies);
        let text = |r: &StorageRow| match r {
            StorageRow::Header(area, n) => format!("{} {n}", area.name()),
            StorageRow::Item(i) => format!("{}={} {}", i.key, i.value, i.flags),
        };
        let rows: Vec<_> = rows.iter().map(text).collect();
        assert_eq!(
            rows,
            ["Local Storage 2", "a=1 ", "b=2 ", "Session Storage 0", "Cookies 1", "sid=x a/ HttpOnly 세션"]
        );
    }

    #[test]
    fn computes_cpu_from_two_samples() {
        let sample = |time: f64, task: f64| {
            json!({ "metrics": [{ "name": "Timestamp", "value": time }, { "name": "TaskDuration", "value": task },
                { "name": "JSHeapUsedSize", "value": 1500 }] })
        };
        let mut metrics = Metrics::default();
        assert!(metrics.rows().is_empty());
        metrics.push(&sample(10.0, 1.0), json!({ "lcp": 5000.0, "cls": 0.05, "fcp": 100.4 }));
        let value = |m: &Metrics, name: &str| {
            m.rows().into_iter().find(|r| r.name.starts_with(name)).map(|r| (r.value, r.rating)).unwrap()
        };
        assert_eq!(value(&metrics, "CPU"), ("-".into(), Rating::None));
        metrics.push(&sample(11.0, 1.25), Value::Null);
        assert_eq!(value(&metrics, "CPU"), ("25%".into(), Rating::None));
        assert_eq!(value(&metrics, "LCP"), ("5000 ms".into(), Rating::Poor));
        assert_eq!(value(&metrics, "CLS"), ("0.050".into(), Rating::Good));
        assert_eq!(value(&metrics, "JS"), ("1.5 kB".into(), Rating::None));
        assert_eq!(value(&metrics, "TTFB"), ("-".into(), Rating::None));
    }
}
