//! 선택한 요소에 적용된 CSS. `CSS.getMatchedStylesForNode` 응답을 우선순위가 높은 규칙부터 줄로 바꾼다.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StyleKind {
    Title,
    Selector,
    Property,
    /// 더 우선하는 규칙에 밀렸거나 꺼진 속성.
    Overridden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StyleLine {
    pub kind: StyleKind,
    pub text: String,
    /// 규칙이 있는 파일과 줄.
    pub source: String,
}

fn line(kind: StyleKind, text: impl Into<String>) -> StyleLine {
    StyleLine { kind, text: text.into(), source: String::new() }
}

struct Rule {
    selector: String,
    source: String,
    properties: Vec<Property>,
}

struct Property {
    name: String,
    value: String,
    longhands: Vec<String>,
    important: bool,
    disabled: bool,
}

/// `sheets`는 스타일시트 id에서 URL을 찾는 표. `brief`면 많은 CSS 변수를 한 줄로 접는다.
pub fn style_lines(
    matched: &Value,
    box_model: &Value,
    sheets: &HashMap<String, String>,
    brief: bool,
) -> Vec<StyleLine> {
    let mut out = box_lines(&box_model["model"]);
    let mut rules = element_rules(matched, "element.style", sheets);
    let own = rules.len();
    for ancestor in array(&matched["inherited"]) {
        let mut inherited = element_rules(ancestor, "부모의 style", sheets);
        for rule in &mut inherited {
            rule.properties.retain(|p| is_inherited(&p.name));
        }
        rules.extend(inherited.into_iter().filter(|r| !r.properties.is_empty()));
    }

    // 상속된 !important는 자신의 선언을 이기지 못하므로 두 묶음을 따로 본다.
    let mut decided = HashSet::new();
    let mut winners = HashSet::new();
    for (group, start) in [(&rules[..own], 0), (&rules[own..], own)] {
        for important in [true, false] {
            for (r, rule) in group.iter().enumerate() {
                for (p, property) in rule.properties.iter().enumerate().rev() {
                    if property.important == important && !property.disabled {
                        let fresh =
                            property.longhands.iter().filter(|n| decided.insert((*n).clone())).count();
                        if fresh > 0 {
                            winners.insert((start + r, p));
                        }
                    }
                }
            }
        }
    }

    for (r, rule) in rules.iter().enumerate() {
        if r == own {
            out.push(line(StyleKind::Title, "상속된 스타일"));
        }
        out.push(StyleLine {
            source: rule.source.clone(),
            ..line(StyleKind::Selector, format!("{} {{", rule.selector))
        });
        let variables = rule.properties.iter().filter(|p| p.name.starts_with("--")).count();
        let folded = brief && variables > 5;
        if folded {
            out.push(line(StyleKind::Property, format!("  --*: 변수 {variables}개 (s로 모두 보기)")));
        }
        for (p, property) in rule.properties.iter().enumerate() {
            if folded && property.name.starts_with("--") {
                continue;
            }
            let kind = if winners.contains(&(r, p)) { StyleKind::Property } else { StyleKind::Overridden };
            out.push(line(kind, format!("  {}: {};", property.name, property.value)));
        }
        out.push(line(StyleKind::Selector, "}"));
    }
    out
}

fn box_lines(model: &Value) -> Vec<StyleLine> {
    let Some(width) = model["width"].as_i64() else { return vec![] };
    let quad = |name: &str| -> Option<[f64; 4]> {
        let q: Vec<f64> = array(&model[name]).iter().filter_map(Value::as_f64).collect();
        (q.len() == 8).then(|| [q[1], q[2], q[5], q[0]])
    };
    let mut out = vec![line(StyleKind::Title, format!("{width} × {}", model["height"]))];
    for (name, outer, inner) in
        [("margin", "margin", "border"), ("border", "border", "padding"), ("padding", "padding", "content")]
    {
        if let (Some(o), Some(i)) = (quad(outer), quad(inner)) {
            let edges = [i[0] - o[0], o[1] - i[1], o[2] - i[2], i[3] - o[3]];
            if edges.iter().any(|e| e.abs() > 0.01) {
                let edges = edges.map(|e| ((e * 100.0).round() / 100.0).to_string());
                out.push(line(StyleKind::Property, format!("  {name}: {}", edges.join(" "))));
            }
        }
    }
    out
}

/// 인라인 스타일, 규칙(우선순위가 높은 것부터), HTML 속성 순서.
fn element_rules(matched: &Value, inline: &str, sheets: &HashMap<String, String>) -> Vec<Rule> {
    let mut rules = Vec::new();
    let mut add = |selector: &str, source: String, style: &Value| {
        let properties = properties(style);
        if !properties.is_empty() {
            rules.push(Rule { selector: selector.into(), source, properties });
        }
    };
    add(inline, String::new(), &matched["inlineStyle"]);
    let all = array(&matched["matchedCSSRules"]);
    let is_browser = |r: &&Value| r["rule"]["origin"] == "user-agent";
    for entry in all.iter().rev().filter(|r| !is_browser(r)) {
        let rule = &entry["rule"];
        add(selector(entry).as_str(), source(&rule["style"], sheets), &rule["style"]);
    }
    add("HTML 속성", String::new(), &matched["attributesStyle"]);
    for entry in all.iter().rev().filter(is_browser) {
        add(selector(entry).as_str(), "브라우저 기본값".into(), &entry["rule"]["style"]);
    }
    rules
}

fn selector(entry: &Value) -> String {
    let list = &entry["rule"]["selectorList"];
    let matching = array(&entry["matchingSelectors"]).iter().filter_map(Value::as_u64);
    let names: Vec<_> = matching.filter_map(|n| list["selectors"][n as usize]["text"].as_str()).collect();
    if names.is_empty() { list["text"].as_str().unwrap_or("?").into() } else { names.join(", ") }
}

fn source(style: &Value, sheets: &HashMap<String, String>) -> String {
    let url = style["styleSheetId"].as_str().and_then(|id| sheets.get(id));
    let path = url.map_or("", |u| u.split(['?', '#']).next().unwrap_or_default());
    let name = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("<style>");
    match style["range"]["startLine"].as_u64() {
        Some(at) => format!("{name}:{}", at + 1),
        None => String::new(),
    }
}

fn properties(style: &Value) -> Vec<Property> {
    let all = array(&style["cssProperties"]);
    // 작성한 선언에는 위치가 있다. 위치 없는 항목은 Chrome이 풀어 쓴 중복이다.
    let written = all.iter().any(|p| p["range"].is_object());
    let wanted = all.iter().filter(|p| p["range"].is_object() == written && p["implicit"] != true);
    wanted
        .map(|p| {
            let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
            let name = text(&p["name"]);
            let mut longhands: Vec<_> =
                array(&p["longhandProperties"]).iter().map(|l| text(&l["name"])).collect();
            if longhands.is_empty() {
                longhands.push(name.clone());
            }
            let disabled = p["disabled"] == true || p["parsedOk"] == false;
            Property {
                name,
                value: text(&p["value"]),
                longhands,
                important: p["important"] == true,
                disabled,
            }
        })
        .collect()
}

fn is_inherited(name: &str) -> bool {
    const PREFIXES: [&str; 7] =
        ["--", "font", "text-align", "text-transform", "text-indent", "list-style", "word-"];
    const NAMES: [&str; 13] = [
        "color",
        "cursor",
        "direction",
        "letter-spacing",
        "line-height",
        "quotes",
        "visibility",
        "white-space",
        "border-collapse",
        "border-spacing",
        "hyphens",
        "tab-size",
        "overflow-wrap",
    ];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn style(declarations: &[(&str, &str)]) -> Value {
        let list: Vec<_> = declarations
            .iter()
            .map(|(name, value)| {
                let mut p = json!({ "name": name, "value": value, "range": {}, "important": value.contains("!important") });
                if *name == "margin" {
                    p["longhandProperties"] = json!([{ "name": "margin-left" }, { "name": "margin-top" }]);
                }
                p
            })
            .collect();
        json!({ "cssProperties": list, "styleSheetId": "s1", "range": { "startLine": 4 } })
    }

    fn rule(selector: &str, origin: &str, style: Value) -> Value {
        json!({ "matchingSelectors": [0], "rule": { "origin": origin, "style": style,
            "selectorList": { "text": selector, "selectors": [{ "text": selector }] } } })
    }

    fn draw(lines: &[StyleLine]) -> Vec<String> {
        let mark = |l: &StyleLine| if l.kind == StyleKind::Overridden { "~" } else { "" };
        lines.iter().map(|l| format!("{}{}", mark(l), l.text.trim())).collect()
    }

    #[test]
    fn orders_rules_and_marks_overridden_ones() {
        let matched = json!({
            "inlineStyle": style(&[("color", "red")]),
            "matchedCSSRules": [
                rule("div", "user-agent", json!({ "cssProperties": [{ "name": "display", "value": "block" }] })),
                rule(".a", "regular", style(&[("margin", "1px"), ("color", "blue !important")])),
                rule(".b", "regular", style(&[("margin-left", "3px"), ("color", "green")])),
            ],
            "inherited": [{ "matchedCSSRules": [rule("body", "regular", style(&[("color", "pink"), ("font-size", "9px"), ("width", "1px")]))] }],
        });
        let sheets = HashMap::from([("s1".to_string(), "http://a/css/app.css?v=1".to_string())]);
        let lines = style_lines(&matched, &Value::Null, &sheets, true);
        assert_eq!(
            draw(&lines),
            [
                "element.style {",
                "~color: red;",
                "}",
                ".b {",
                "margin-left: 3px;",
                "~color: green;",
                "}",
                ".a {",
                "margin: 1px;",
                "color: blue !important;",
                "}",
                "div {",
                "display: block;",
                "}",
                "상속된 스타일",
                "body {",
                "~color: pink;",
                "font-size: 9px;",
                "}",
            ]
        );
        assert_eq!(lines[3].source, "app.css:5");
    }

    #[test]
    fn skips_expanded_duplicates_and_disabled_declarations() {
        let style = json!({ "cssProperties": [
            { "name": "color", "value": "red", "range": {}, "disabled": true },
            { "name": "padding", "value": "4px", "range": {}, "longhandProperties": [{ "name": "padding-top" }] },
            { "name": "padding-top", "value": "4px" }] });
        let lines = style_lines(&json!({ "inlineStyle": style }), &Value::Null, &HashMap::new(), true);
        assert_eq!(draw(&lines), ["element.style {", "~color: red;", "padding: 4px;", "}"]);
    }

    #[test]
    fn folds_many_variables() {
        let names: Vec<_> = (0..6).map(|n| format!("--v{n}")).collect();
        let mut all: Vec<_> = names.iter().map(|n| (n.as_str(), "1")).collect();
        all.push(("color", "red"));
        let matched = json!({ "inlineStyle": style(&all) });
        let draw = |brief| draw(&style_lines(&matched, &Value::Null, &HashMap::new(), brief));
        assert_eq!(draw(true), ["element.style {", "--*: 변수 6개 (s로 모두 보기)", "color: red;", "}"]);
        assert_eq!(draw(false).len(), 9);
    }

    #[test]
    fn describes_the_box() {
        let model = json!({ "model": { "content": [15, 12, 750, 12, 750, 68, 15, 68], "padding": [11, 8, 754, 8, 754, 72, 11, 72],
            "border": [11, 8, 754, 8, 754, 72, 11, 72], "margin": [8, 7, 756, 7, 756, 73, 8, 73], "width": 743, "height": 64 } });
        let lines = style_lines(&json!({}), &model, &HashMap::new(), true);
        assert_eq!(draw(&lines), ["743 × 64", "margin: 1 2 1 3", "padding: 4 4 4 4"]);
    }
}
