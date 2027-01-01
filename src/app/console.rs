use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Level {
    Log,
    Info,
    Warn,
    Error,
    Debug,
    Input,
    Output,
}

#[derive(Clone, Debug)]
pub struct ConsoleEntry {
    pub level: Level,
    pub text: String,
    /// 복사할 때 전체 JSON을 가져올 객체. JSON이나 HTML로 바꿀 수 있는 객체가 정확히 하나일 때만 있다.
    pub object_id: Option<String>,
    pub source: String,
    /// 스크립트의 id, 줄, 열. 소스맵이 있으면 원본의 자리를 보여 준다.
    pub at: Option<(String, usize, usize)>,
}

fn script_place(at: &Value) -> Option<(String, usize, usize)> {
    let number = |key: &str| at[key].as_u64().map(|n| n as usize);
    Some((at["scriptId"].as_str()?.into(), number("lineNumber")?, number("columnNumber")?))
}

/// Console 탭의 수준 필터. 첫 번째는 전체다.
pub const FILTERS: [&str; 4] = ["전체", "오류", "경고", "로그"];

impl ConsoleEntry {
    pub fn matches(&self, filter: usize) -> bool {
        match filter {
            0 => true,
            1 => self.level == Level::Error,
            2 => self.level == Level::Warn,
            _ => matches!(self.level, Level::Log | Level::Info | Level::Debug),
        }
    }

    pub fn new(level: Level, text: impl Into<String>) -> ConsoleEntry {
        ConsoleEntry { level, text: text.into(), object_id: None, source: String::new(), at: None }
    }
}

pub fn entry_from_event(method: &str, params: &Value) -> Option<ConsoleEntry> {
    match method {
        "Runtime.consoleAPICalled" => {
            let args: Vec<_> = params["args"].as_array()?.iter().collect();
            let mut text = format_arguments(&args);
            let level = match params["type"].as_str()? {
                "endGroup" => return None,
                "clear" => {
                    text = "console.clear()".into();
                    Level::Log
                }
                "assert" => {
                    text.insert_str(0, "Assertion failed: ");
                    Level::Error
                }
                "info" => Level::Info,
                "debug" => Level::Debug,
                "warning" => Level::Warn,
                "error" => Level::Error,
                _ => Level::Log,
            };
            let frame = &params["stackTrace"]["callFrames"][0];
            let (source, at) = (location(frame), script_place(frame));
            Some(ConsoleEntry { level, text, object_id: only_object(&args), source, at })
        }
        "Runtime.exceptionThrown" => Some(entry_from_exception(&params["exceptionDetails"])),
        "Log.entryAdded" => {
            let entry = &params["entry"];
            let level = match entry["level"].as_str()? {
                "error" => Level::Error,
                "warning" => Level::Warn,
                "verbose" => Level::Debug,
                _ => Level::Info,
            };
            let text = entry["text"].as_str()?;
            Some(ConsoleEntry { source: location(entry), ..ConsoleEntry::new(level, text) })
        }
        _ => None,
    }
}

/// `Runtime.evaluate` 응답을 결과나 예외 항목으로 바꾼다.
pub fn entry_from_evaluate(response: &Value) -> ConsoleEntry {
    if response["exceptionDetails"].is_object() {
        return entry_from_exception(&response["exceptionDetails"]);
    }
    let result = &response["result"];
    ConsoleEntry {
        object_id: only_object(&[result]),
        ..ConsoleEntry::new(Level::Output, format_value(result))
    }
}

fn entry_from_exception(details: &Value) -> ConsoleEntry {
    let mut text = details["text"].as_str().unwrap_or("Uncaught").to_string();
    if details["exception"].is_object() {
        text = format!("{text} {}", format_value(&details["exception"]));
    }
    let at = script_place(details);
    ConsoleEntry { source: location(details), at, ..ConsoleEntry::new(Level::Error, text) }
}

fn only_object(args: &[&Value]) -> Option<String> {
    let mut objects = args.iter().filter(|a| a["type"] == "object" && a["objectId"].is_string());
    let object = objects.next().filter(|_| objects.next().is_none())?;
    let plain = matches!(object["subtype"].as_str(), None | Some("array" | "map" | "set" | "node"));
    plain.then(|| object["objectId"].as_str().map(String::from))?
}

/// `파일이름:줄`. 파일 이름이 없으면 호스트.
fn location(at: &Value) -> String {
    let url = at["url"].as_str().unwrap_or_default();
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let Some(name) = path.rsplit('/').find(|s| !s.is_empty()) else { return String::new() };
    match at["lineNumber"].as_u64() {
        Some(line) => format!("{name}:{}", line + 1),
        None => name.into(),
    }
}

fn format_arguments(args: &[&Value]) -> String {
    let (mut parts, mut rest) = (Vec::new(), args);
    if let [first, others @ ..] = args
        && let Some(template) = first["value"].as_str().filter(|s| s.contains('%') && !others.is_empty())
    {
        let (text, used) = apply_specifiers(template, others);
        parts.push(text);
        rest = &others[used..];
    }
    parts.extend(rest.iter().map(|a| format_value(a)));
    parts.join(" ")
}

/// `%s`, `%d` 같은 console 서식을 적용하고, 쓴 인자 수를 함께 돌려준다.
fn apply_specifiers(template: &str, args: &[&Value]) -> (String, usize) {
    let mut out = String::new();
    let mut used = 0;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        let spec = if c == '%' { chars.peek().copied() } else { None };
        match (spec, args.get(used)) {
            (Some('%'), _) => out.push('%'),
            (Some('c'), Some(_)) => used += 1,
            (Some('d' | 'i'), Some(arg)) => {
                let number = arg["value"].as_f64().map(|n| n.trunc().to_string());
                out.push_str(&number.unwrap_or_else(|| "NaN".into()));
                used += 1;
            }
            (Some('s' | 'f' | 'o' | 'O'), Some(arg)) => {
                out.push_str(&format_value(arg));
                used += 1;
            }
            _ => {
                out.push(c);
                continue;
            }
        }
        chars.next();
    }
    (out, used)
}

pub(super) fn format_value(v: &Value) -> String {
    if let Some(text) = v["value"].as_str().or(v["unserializableValue"].as_str()) {
        return text.into();
    }
    if v["preview"].is_object() {
        return format_preview(&v["preview"]);
    }
    match (v["type"].as_str(), v["description"].as_str()) {
        (Some("undefined"), _) => "undefined".into(),
        (_, Some(description)) => description.into(),
        _ => v["value"].to_string(),
    }
}

fn format_preview(preview: &Value) -> String {
    let description = preview["description"].as_str().unwrap_or_default();
    if preview["type"] == "string" {
        return format!("\"{description}\"");
    }
    let list = |key: &str| preview[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let property = |p: &Value| match (p["type"].as_str(), p["value"].as_str().unwrap_or_default()) {
        (Some("string"), value) => format!("\"{value}\""),
        (Some("accessor"), _) => "(...)".into(),
        (Some("function"), _) => "ƒ".into(),
        (_, value) => value.into(),
    };
    let named = |p: &Value| format!("{}: {}", p["name"].as_str().unwrap_or_default(), property(p));
    let entry = |e: &Value| match e["key"].is_object() {
        true => format!("{} => {}", format_preview(&e["key"]), format_preview(&e["value"])),
        false => format_preview(&e["value"]),
    };
    let join = |mut parts: Vec<String>| {
        if preview["overflow"] == true {
            parts.push("…".into());
        }
        parts.join(", ")
    };
    match preview["subtype"].as_str() {
        Some("array" | "typedarray") => {
            format!("[{}]", join(list("properties").iter().map(property).collect()))
        }
        Some("map" | "set") => {
            format!("{description} {{{}}}", join(list("entries").iter().map(entry).collect()))
        }
        Some(_) => description.into(),
        None if preview["properties"].as_array().is_none_or(|p| p.is_empty()) && description != "Object" => {
            description.into()
        }
        None => {
            let name = if description == "Object" { String::new() } else { format!("{description} ") };
            format!("{name}{{{}}}", join(list("properties").iter().map(named).collect()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(kind: &str, args: Value) -> Option<ConsoleEntry> {
        let frame = json!({ "url": "http://localhost:3000/src/app.js?v=1", "lineNumber": 11 });
        let params = json!({ "type": kind, "args": args, "stackTrace": { "callFrames": [frame] } });
        entry_from_event("Runtime.consoleAPICalled", &params)
    }

    fn text(args: Value) -> String {
        call("log", args).unwrap().text
    }

    fn object(id: &str, preview: Value) -> Value {
        json!({ "type": "object", "className": "Object", "description": "Object", "objectId": id, "preview": preview })
    }

    fn string(s: &str) -> Value {
        json!({ "type": "string", "value": s })
    }

    #[test]
    fn formats_arguments() {
        let x = json!({ "type": "object", "description": "Object", "overflow": false,
            "properties": [{ "name": "x", "type": "number", "value": "1" }] });
        let entry = call(
            "log",
            json!([string("a"), { "type": "number", "value": 1, "description": "1" }, object("id-1", x),
                { "type": "object", "subtype": "null", "value": null }, { "type": "undefined" },
                { "type": "number", "unserializableValue": "-0", "description": "-0" }]),
        )
        .unwrap();
        assert_eq!(entry.text, "a 1 {x: 1} null undefined -0");
        assert_eq!(entry.object_id.as_deref(), Some("id-1"));
        assert_eq!(entry.source, "app.js:12");
    }

    #[test]
    fn copies_json_only_for_a_single_plain_object() {
        let plain = object("a", json!({ "properties": [] }));
        let mut node = object("b", json!({ "subtype": "node", "description": "div#app", "properties": [] }));
        node["subtype"] = "node".into();
        assert_eq!(call("log", json!([plain, plain])).unwrap().object_id, None);
        assert_eq!(call("log", json!([node])).unwrap().object_id.as_deref(), Some("b"));
        let mut date = object("c", json!({ "subtype": "date", "description": "Thu", "properties": [] }));
        date["subtype"] = "date".into();
        assert_eq!(call("log", json!([date])).unwrap().object_id, None);
        assert_eq!(text(json!([node])), "div#app");
    }

    #[test]
    fn formats_previews() {
        let cases = [
            (
                json!({ "subtype": "array", "description": "Array(9)", "overflow": true,
                    "properties": [{ "name": "0", "type": "string", "value": "가" }, { "name": "1", "type": "object", "value": "Object" }] }),
                "[\"가\", Object, …]",
            ),
            (
                json!({ "description": "User", "properties": [{ "name": "id", "type": "accessor" }] }),
                "User {id: (...)}",
            ),
            (
                json!({ "description": "Object", "properties": [{ "name": "f", "type": "function", "value": "" }] }),
                "{f: ƒ}",
            ),
            (
                json!({ "subtype": "map", "description": "Map(1)", "properties": [],
                    "entries": [{ "key": { "type": "string", "description": "k", "properties": [] },
                        "value": { "type": "number", "description": "1", "properties": [] } }] }),
                "Map(1) {\"k\" => 1}",
            ),
            (
                json!({ "subtype": "set", "description": "Set(1)", "properties": [],
                    "entries": [{ "value": { "type": "number", "description": "1", "properties": [] } }] }),
                "Set(1) {1}",
            ),
        ];
        for (preview, want) in cases {
            let mut value = object("id", preview.clone());
            value["subtype"] = preview["subtype"].clone();
            assert_eq!(text(json!([value])), want);
        }
        assert_eq!(
            text(json!([{ "type": "function", "description": "() => 1", "objectId": "f" }])),
            "() => 1"
        );
        assert_eq!(text(json!([{ "type": "object", "description": "Window", "objectId": "w" }])), "Window");
    }

    #[test]
    fn applies_format_specifiers() {
        let n = json!({ "type": "number", "value": 3.7, "description": "3.7" });
        assert_eq!(
            text(json!([
                string("%c[vite]%c %s: %d%% %f"),
                string("color:red"),
                string(""),
                string("ok"),
                n,
                n
            ])),
            "[vite] ok: 3% 3.7"
        );
        assert_eq!(text(json!([string("100% %s")])), "100% %s");
        assert_eq!(text(json!([string("%s"), string("a"), string("b")])), "a b");
    }

    #[test]
    fn maps_levels() {
        let level = |kind| call(kind, json!([string("m")])).map(|e| (e.level, e.text));
        for (kind, want, text) in [
            ("log", Level::Log, "m"),
            ("info", Level::Info, "m"),
            ("debug", Level::Debug, "m"),
            ("warning", Level::Warn, "m"),
            ("error", Level::Error, "m"),
            ("assert", Level::Error, "Assertion failed: m"),
        ] {
            assert_eq!(level(kind), Some((want, text.to_string())), "{kind}");
        }
        assert_eq!(level("endGroup"), None);
        assert_eq!(call("clear", json!([])).unwrap().text, "console.clear()");
    }

    #[test]
    fn reads_exceptions_and_browser_logs() {
        let details = json!({ "text": "Uncaught (in promise)", "lineNumber": 4, "url": "http://a.com/x.js",
            "exception": { "type": "object", "subtype": "error", "description": "Error: boom\n    at f" } });
        let entry =
            entry_from_event("Runtime.exceptionThrown", &json!({ "exceptionDetails": details })).unwrap();
        assert_eq!((entry.level, entry.source.as_str()), (Level::Error, "x.js:5"));
        assert_eq!(entry.text, "Uncaught (in promise) Error: boom\n    at f");

        let log = json!({ "entry": { "source": "network", "level": "error", "text": "404", "url": "http://a.com/" } });
        let entry = entry_from_event("Log.entryAdded", &log).unwrap();
        assert_eq!((entry.level, entry.text.as_str(), entry.source.as_str()), (Level::Error, "404", "a.com"));
        assert_eq!(entry_from_event("Runtime.executionContextCreated", &json!({})).map(|e| e.text), None);
    }

    #[test]
    fn reads_evaluation_results() {
        let ok = entry_from_evaluate(&json!({ "result": string("a\nb") }));
        assert_eq!((ok.level, ok.text.as_str()), (Level::Output, "a\nb"));
        let thrown = json!({ "result": string("x"), "exceptionDetails": { "text": "Uncaught", "exception": string("x") } });
        let failed = entry_from_evaluate(&thrown);
        assert_eq!((failed.level, failed.text.as_str()), (Level::Error, "Uncaught x"));
    }
}
