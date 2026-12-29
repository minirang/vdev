//! 선택한 요소에 적용된 CSS. `CSS.getMatchedStylesForNode` 응답을 우선순위가 높은 규칙부터 줄로 바꾼다.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use serde_json::{Value, json};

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
    /// 규칙이 있는 파일과 줄. 선언이면 적용되지 않는 이유.
    pub source: String,
    /// 이 줄이 속한 규칙. 브라우저 기본값처럼 고칠 수 없으면 `None`.
    pub block: Option<Arc<Block>>,
    /// 선언이 `block.text`에서 차지하는 자리.
    pub span: Option<Range<usize>>,
    /// 고칠 수 있는 선택자의 위치와 전체 내용.
    pub selector: Option<(Value, String)>,
}

/// 스타일시트에 적힌 `{}` 안의 내용과 그 위치.
#[derive(Debug, PartialEq)]
pub struct Block {
    pub sheet: String,
    pub range: Value,
    pub text: String,
}

impl Block {
    fn new(style: &Value) -> Option<Arc<Block>> {
        let sheet = style["styleSheetId"].as_str()?.into();
        let text = style["cssText"].as_str()?.into();
        let range = Some(&style["range"]).filter(|r| r.is_object())?.clone();
        Some(Arc::new(Block { sheet, range, text }))
    }

    /// 스타일시트의 줄과 열(UTF-16)을 `text`의 바이트 위치로 바꾼다.
    fn offset(&self, line: &Value, column: &Value) -> Option<usize> {
        let (first, indent) = (self.range["startLine"].as_u64()?, self.range["startColumn"].as_u64()?);
        let line = line.as_u64()?.checked_sub(first)? as usize;
        let column = column.as_u64()?;
        let (start, column) = match line {
            0 => (0, column.checked_sub(indent)?),
            n => (self.text.match_indices('\n').nth(n - 1)?.0 + 1, column),
        };
        let mut left = column as usize;
        for (n, c) in self.text[start..].char_indices() {
            if left == 0 {
                return Some(start + n);
            }
            left = left.checked_sub(c.len_utf16())?;
        }
        (left == 0).then_some(self.text.len())
    }

    fn span(&self, range: &Value) -> Option<Range<usize>> {
        let start = self.offset(&range["startLine"], &range["startColumn"])?;
        let end = self.offset(&range["endLine"], &range["endColumn"])?;
        self.text.get(start..end)?.contains(':').then_some(start..end)
    }

    /// `이름: 값` 형태의 선언과, 주석으로 꺼 두었는지.
    pub fn declaration(&self, span: &Range<usize>) -> (String, bool) {
        let text = self.text[span.clone()].trim();
        let commented = text.strip_prefix("/*").and_then(|t| t.strip_suffix("*/"));
        let declaration = commented.unwrap_or(text).trim().trim_end_matches([';', ' ']);
        (declaration.into(), commented.is_some())
    }

    pub fn replace(&self, span: Range<usize>, new: &str) -> String {
        let (before, after) = (&self.text[..span.start], &self.text[span.end..]);
        let semicolon = if new.is_empty() || is_closed(before) { "" } else { ";" };
        format!("{before}{semicolon}{new}{after}")
    }

    pub fn append(&self, new: &str) -> String {
        let body = self.text.trim_end();
        let (semicolon, tail) = (if is_closed(body) { "" } else { ";" }, &self.text[body.len()..]);
        // 여러 줄로 쓴 규칙이면 마지막 줄의 들여쓰기를 따른다.
        let last = body.rfind('\n').map(|n| &body[n..]);
        let gap = match last {
            Some(line) => &line[..line.len() - line.trim_start().len()],
            None if body.is_empty() => "",
            None => " ",
        };
        format!("{body}{semicolon}{gap}{new}{tail}")
    }
}

/// 뒤에 선언을 바로 붙여도 되는지. 마지막 선언에는 `;`이 없을 수 있다.
fn is_closed(css: &str) -> bool {
    let mut css = css.trim_end();
    while let Some(start) = css.strip_suffix("*/").and_then(|c| c.rfind("/*")) {
        css = css[..start].trim_end();
    }
    css.is_empty() || css.ends_with(';')
}

/// 값의 첫 숫자를 한 단계 올리거나 내린다. 색상 코드나 이름에 든 숫자는 건너뛴다.
pub fn nudge(declaration: &str, up: bool) -> Option<String> {
    let value = declaration.find(':')? + 1;
    let bytes = declaration.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'#' | b'.' | 0x80..);
    let is_start = |n: usize| {
        let digit = |n: usize| bytes.get(n).is_some_and(u8::is_ascii_digit);
        let number = digit(n) || bytes[n] == b'.' && digit(n + 1);
        let before = bytes[n - 1];
        number && !word(before) && !(before == b'-' && (word(bytes[n - 2]) || bytes[n - 2] == b'-'))
    };
    let digits = (value..bytes.len()).find(|n| is_start(*n))?;
    let start = if bytes[digits - 1] == b'-' { digits - 1 } else { digits };
    let length = bytes[digits..].iter().take_while(|b| b.is_ascii_digit() || **b == b'.').count();
    let (number, rest) = (&declaration[start..digits + length], &declaration[digits + length..]);
    let decimals = number.split_once('.').map_or(0, |(_, d)| d.len());
    let name = declaration[..value - 1].trim();
    let unitless = !rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '%');
    let fine = decimals > 0 || unitless && matches!(name, "opacity" | "line-height" | "scale" | "zoom");
    let (step, decimals) = if fine { (0.1, decimals.max(1)) } else { (1.0, 0) };
    let next = number.parse::<f64>().ok()? + if up { step } else { -step };
    let mut text = format!("{next:.decimals$}");
    if fine {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    let text = if text == "-0" { "0" } else { &text };
    Some(format!("{}{text}{rest}", &declaration[..start]))
}

fn line(kind: StyleKind, text: impl Into<String>) -> StyleLine {
    StyleLine { kind, text: text.into(), source: String::new(), block: None, span: None, selector: None }
}

struct Rule {
    selector: String,
    source: String,
    block: Option<Arc<Block>>,
    whole: Option<(Value, String)>,
    properties: Vec<Property>,
}

struct Property {
    name: String,
    value: String,
    longhands: Vec<String>,
    important: bool,
    /// 적용되지 않는 이유.
    disabled: Option<&'static str>,
    span: Option<Range<usize>>,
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
                    if property.important == important && property.disabled.is_none() {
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
            block: rule.block.clone(),
            selector: rule.whole.clone(),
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
            out.push(StyleLine {
                source: property.disabled.unwrap_or_default().into(),
                block: rule.block.clone().filter(|_| property.span.is_some()),
                span: property.span.clone(),
                ..line(kind, format!("  {}: {};", property.name, property.value))
            });
        }
        out.push(StyleLine { block: rule.block.clone(), ..line(StyleKind::Selector, "}") });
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
    let mut add = |selector: &str, source: String, style: &Value, whole: Option<(Value, String)>| {
        let block = Block::new(style);
        let properties = properties(style, block.as_deref());
        // 빈 규칙도 선언을 넣을 수 있게 남긴다.
        if !properties.is_empty() || block.is_some() {
            rules.push(Rule { selector: selector.into(), source, block, whole, properties });
        }
    };
    add(inline, String::new(), &matched["inlineStyle"], None);
    let all = array(&matched["matchedCSSRules"]);
    let is_browser = |r: &&Value| r["rule"]["origin"] == "user-agent";
    for entry in all.iter().rev().filter(|r| !is_browser(r)) {
        let rule = &entry["rule"];
        add(selector(entry).as_str(), source(&rule["style"], sheets), &rule["style"], whole_selector(rule));
    }
    add("HTML 속성", String::new(), &matched["attributesStyle"], None);
    for entry in all.iter().rev().filter(is_browser) {
        add(selector(entry).as_str(), "브라우저 기본값".into(), &entry["rule"]["style"], None);
    }
    rules
}

fn selector(entry: &Value) -> String {
    let list = &entry["rule"]["selectorList"];
    let matching = array(&entry["matchingSelectors"]).iter().filter_map(Value::as_u64);
    let names: Vec<_> = matching.filter_map(|n| list["selectors"][n as usize]["text"].as_str()).collect();
    if names.is_empty() { list["text"].as_str().unwrap_or("?").into() } else { names.join(", ") }
}

/// 화면에는 맞는 선택자만 보이지만 고칠 때는 `.a, .b` 전체를 다룬다.
fn whole_selector(rule: &Value) -> Option<(Value, String)> {
    let list = &rule["selectorList"];
    let all = array(&list["selectors"]);
    let (first, last) = (&all.first()?["range"], &all.last()?["range"]);
    let range = json!({ "startLine": first["startLine"].as_u64()?, "startColumn": first["startColumn"].as_u64()?,
        "endLine": last["endLine"].as_u64()?, "endColumn": last["endColumn"].as_u64()? });
    Some((range, list["text"].as_str()?.into()))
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

fn properties(style: &Value, block: Option<&Block>) -> Vec<Property> {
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
            let disabled = match () {
                _ if p["disabled"] == true => Some("꺼짐"),
                _ if p["parsedOk"] == false => Some("잘못된 값"),
                _ => None,
            };
            Property {
                name,
                value: text(&p["value"]),
                longhands,
                important: p["important"] == true,
                disabled,
                span: block.and_then(|b| b.span(&p["range"])),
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

    fn block(text: &str) -> Block {
        let range = json!({ "startLine": 1, "startColumn": 6, "endLine": 9, "endColumn": 0 });
        Block { sheet: "s".into(), range, text: text.into() }
    }

    #[test]
    fn finds_declarations_by_utf16_position() {
        let block = block(" /* 😀 */ a: 1;\n  b: '가😀'; c: 2");
        let span = |line, from, to| {
            let range = json!({ "startLine": line, "startColumn": from, "endLine": line, "endColumn": to });
            block.span(&range).map(|s| block.text[s].to_string())
        };
        assert_eq!(span(1, 16, 21).as_deref(), Some("a: 1;"));
        assert_eq!(span(2, 2, 11).as_deref(), Some("b: '가😀';"));
        assert_eq!(span(2, 12, 16).as_deref(), Some("c: 2"));
        assert_eq!((span(2, 12, 17), span(5, 0, 1), span(1, 0, 2)), (None, None, None));
    }

    #[test]
    fn writes_declarations() {
        for (text, want) in [
            ("", "x: 0;"),
            (" a: 1 ", " a: 1; x: 0; "),
            ("a: 1; /* b: 2; */", "a: 1; /* b: 2; */ x: 0;"),
            ("a: 1 /* c */", "a: 1 /* c */; x: 0;"),
            ("\n    a: 1;\n    b: 2\n  ", "\n    a: 1;\n    b: 2;\n    x: 0;\n  "),
        ] {
            assert_eq!(block(text).append("x: 0;"), want);
        }
        assert_eq!(block("a:1 /* b: 2 */").replace(4..14, "b: 2;"), "a:1 ;b: 2;");
        assert_eq!(block("a:1 /* b: 2 */").replace(4..14, ""), "a:1 ");
        assert_eq!(block("/* a: 1; */").declaration(&(0..11)), ("a: 1".into(), true));
    }

    #[test]
    fn nudges_numbers() {
        for (text, up, down) in [
            ("width: 3px", "width: 4px", "width: 2px"),
            ("margin:-1px 5px", "margin:0px 5px", "margin:-2px 5px"),
            ("opacity: 1", "opacity: 1.1", "opacity: 0.9"),
            ("top: .5em", "top: 0.6em", "top: 0.4em"),
            ("width: 1.25rem", "width: 1.35rem", "width: 1.15rem"),
            ("line-height: 20px", "line-height: 21px", "line-height: 19px"),
            (
                "border: var(--w-2) solid #123 7px",
                "border: var(--w-2) solid #123 8px",
                "border: var(--w-2) solid #123 6px",
            ),
        ] {
            assert_eq!(nudge(text, true).as_deref(), Some(up));
            assert_eq!(nudge(text, false).as_deref(), Some(down));
        }
        for text in ["color: red", "color: #1a2", "x1: a", "a:가1", "--x: --1"] {
            assert_eq!(nudge(text, true), None, "{text}");
        }
    }
}
