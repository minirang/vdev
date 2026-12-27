//! Sources, Application, Performance에 보여 줄 데이터.

use serde_json::Value;

use crate::text::human_size;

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
    let order = |kind: &str| ["Document", "Script", "Stylesheet"].iter().position(|k| *k == kind);
    out.sort_by_key(|r| order(&r.kind));
    out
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
    use serde_json::json;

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
