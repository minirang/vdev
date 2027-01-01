//! 소스맵. 번들된 코드의 자리와 원본의 자리를 서로 바꾼다.

use std::sync::Arc;

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub struct Source {
    pub url: String,
    pub text: Option<Arc<str>>,
}

/// 번들의 (`line`, `column`)부터 다음 조각 전까지가 원본의 어디인지. 열은 UTF-16으로 센다.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Segment {
    line: u32,
    column: u32,
    /// 원본이 없는 코드(번들러가 넣은 것)면 `None`.
    origin: Option<Origin>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Origin {
    source: u32,
    line: u32,
    column: u32,
}

#[derive(Debug, Default, PartialEq)]
pub struct SourceMap {
    pub sources: Vec<Source>,
    /// 번들의 자리 순서.
    segments: Vec<Segment>,
}

impl SourceMap {
    /// `base`는 소스맵의 주소. 원본의 상대 주소를 푸는 데 쓴다.
    pub fn parse(text: &str, base: &str) -> Option<SourceMap> {
        // XSSI를 막으려고 붙이는 첫 줄.
        let text = if text.starts_with(")]}") { text.split_once('\n')?.1 } else { text };
        let json: Value = serde_json::from_str(text).ok()?;
        let mut map = SourceMap::default();
        match json["sections"].as_array() {
            Some(sections) => {
                for section in sections {
                    let offset = |key: &str| section["offset"][key].as_u64().unwrap_or_default() as u32;
                    map.add(&section["map"], base, (offset("line"), offset("column")))?;
                }
            }
            None => map.add(&json, base, (0, 0))?,
        }
        map.segments.sort_by_key(|s| (s.line, s.column));
        Some(map)
    }

    fn add(&mut self, json: &Value, base: &str, (line, column): (u32, u32)) -> Option<()> {
        let first = self.sources.len() as u32;
        let root = json["sourceRoot"].as_str().unwrap_or_default();
        for (n, source) in json["sources"].as_array()?.iter().enumerate() {
            let name = source.as_str().unwrap_or_default();
            let slash = if root.is_empty() || root.ends_with('/') { "" } else { "/" };
            let url = join_url(base, &format!("{root}{slash}{name}"));
            let text = json["sourcesContent"][n].as_str().map(Arc::from);
            self.sources.push(Source { url, text });
        }
        let count = self.sources.len() as u32 - first;
        // 번들의 열만 줄마다 0에서 시작하고, 나머지는 앞 조각에서 이어 센다.
        let mut at = [0i64; 4];
        for (n, row) in json["mappings"].as_str()?.split(';').enumerate() {
            at[0] = 0;
            for segment in row.split(',').filter(|s| !s.is_empty()) {
                let fields = decode(segment)?;
                for (slot, delta) in at.iter_mut().zip(&fields) {
                    *slot += delta;
                }
                let number = |n: i64| u32::try_from(n).ok();
                let origin = match fields.len() {
                    0..4 => None,
                    _ => Some(Origin {
                        source: first + number(at[1]).filter(|s| *s < count)?,
                        line: number(at[2])?,
                        column: number(at[3])?,
                    }),
                };
                let shift = if n == 0 { column } else { 0 };
                self.segments.push(Segment { line: line + n as u32, column: number(at[0])? + shift, origin });
            }
        }
        Some(())
    }

    /// 번들의 자리에 해당하는 원본의 번호, 줄, 열.
    pub fn original(&self, line: usize, column: usize) -> Option<(usize, usize, usize)> {
        let place = (line as u32, column as u32);
        let at = self.segments.partition_point(|s| (s.line, s.column) <= place).checked_sub(1)?;
        let found = self.segments[at];
        let origin = found.origin.filter(|_| found.line == place.0)?;
        Some((origin.source as usize, origin.line as usize, origin.column as usize))
    }

    /// 원본의 자리나, 같은 파일에서 그 뒤에 처음 나오는 코드가 번들의 어디인지.
    pub fn generated(&self, source: usize, line: usize, column: usize) -> Option<(usize, usize)> {
        let wanted = (line as u32, column as u32);
        let places = self.segments.iter().filter_map(|s| Some((s.origin?, s.line, s.column)));
        let after = places
            .filter(|(o, ..)| o.source as usize == source && (o.line, o.column) >= wanted)
            .min_by_key(|(o, line, column)| (o.line, o.column, *line, *column));
        after.map(|(_, line, column)| (line as usize, column as usize))
    }

    pub fn find(&self, url: &str) -> Option<usize> {
        self.sources.iter().position(|s| s.url == url)
    }
}

/// Base64 VLQ. 한 글자에 5비트씩, 낮은 자리부터 온다.
fn decode(segment: &str) -> Option<Vec<i64>> {
    let (mut out, mut value, mut shift) = (Vec::with_capacity(5), 0i64, 0);
    for byte in segment.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        if shift > 30 {
            return None;
        }
        value |= i64::from(digit & 31) << shift;
        shift += 5;
        if digit & 32 == 0 {
            out.push(if value & 1 == 1 { -(value >> 1) } else { value >> 1 });
            (value, shift) = (0, 0);
        }
    }
    (shift == 0).then_some(out)
}

/// 상대 주소를 푼다. `webpack://app/./src/a.ts` 같은 주소의 `.`과 `..`도 정리한다.
pub fn join_url(base: &str, url: &str) -> String {
    let scheme = |url: &str| {
        let name = url.split_once(':')?.0;
        let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
        (plain && name.len() > 1).then_some(name.len())
    };
    let base = base.split(['?', '#']).next().unwrap_or_default();
    let host = |url: &str| url.find("://").map(|n| url[n + 3..].find('/').map_or(url.len(), |m| n + 3 + m));
    let full = match (scheme(url), host(base)) {
        (Some(_), _) => url.to_string(),
        (None, None) => return url.into(),
        (None, Some(end)) if url.starts_with("//") => {
            format!("{}{url}", &base[..base[..end].find("//").unwrap_or(0)])
        }
        (None, Some(end)) if url.starts_with('/') => format!("{}{url}", &base[..end]),
        (None, Some(end)) => {
            format!("{}/{url}", &base[..base.rfind('/').filter(|n| *n >= end).unwrap_or(end)])
        }
    };
    let Some(end) = host(&full).filter(|end| *end < full.len()) else { return full };
    let (path, query) = full[end..].split_at(full[end..].find('?').unwrap_or(full.len() - end));
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/').skip(1) {
        match part {
            "." => {}
            ".." => _ = parts.pop(),
            _ => parts.push(part),
        }
    }
    format!("{}/{}{query}", &full[..end], parts.join("/"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn maps_both_ways() {
        // 번들 0:0 → a 0:0, 0:8 → a 2:4, 0:20 → 원본 없음, 1:2 → b 0:1
        let map = json!({ "version": 3, "sourceRoot": "", "sources": ["../src/a.ts", "b.ts"],
            "sourcesContent": ["one\ntwo\nthree", null], "mappings": "AAAA,QAEI,Y;ECFH" });
        let map = SourceMap::parse(&format!(")]}}'\n{map}"), "http://a/dist/app.js.map").unwrap();
        let urls: Vec<_> = map.sources.iter().map(|s| s.url.as_str()).collect();
        assert_eq!(urls, ["http://a/src/a.ts", "http://a/dist/b.ts"]);
        assert_eq!(map.sources[0].text.as_deref(), Some("one\ntwo\nthree"));
        assert_eq!(map.original(0, 3), Some((0, 0, 0)));
        assert_eq!(map.original(0, 10), Some((0, 2, 4)));
        assert_eq!((map.original(0, 25), map.original(1, 0), map.original(9, 0)), (None, None, None));
        assert_eq!(map.original(1, 5), Some((1, 0, 1)));
        assert_eq!(map.generated(0, 1, 0), Some((0, 8)), "slides to the next line with code");
        assert_eq!((map.generated(0, 3, 0), map.generated(1, 0, 0)), (None, Some((1, 2))));
    }

    #[test]
    fn reads_index_maps() {
        let part = |name: &str| json!({ "sources": [name], "mappings": "AAAA;AACA" });
        let map = json!({ "version": 3, "sections": [
            { "offset": { "line": 0, "column": 5 }, "map": part("a") },
            { "offset": { "line": 10, "column": 0 }, "map": part("b") }] });
        let map = SourceMap::parse(&map.to_string(), "http://a/x.map").unwrap();
        assert_eq!((map.original(0, 2), map.original(0, 5)), (None, Some((0, 0, 0))));
        assert_eq!((map.original(1, 0), map.original(11, 3)), (Some((0, 1, 0)), Some((1, 1, 0))));
    }

    #[test]
    fn rejects_broken_maps() {
        for text in
            ["", "{}", "[]", r#"{"sources":["a"],"mappings":"!"}"#, r#"{"sources":[],"mappings":"AAAA"}"#]
        {
            assert_eq!(SourceMap::parse(text, "http://a/"), None, "{text}");
        }
        assert!(decode(&"g".repeat(50)).is_none());
    }

    #[test]
    fn joins_urls() {
        for (base, url, want) in [
            ("http://a/js/x.map", "y.ts", "http://a/js/y.ts"),
            ("http://a/js/x.map?v=1", "../../src/y.ts", "http://a/src/y.ts"),
            ("http://a", "y.ts", "http://a/y.ts"),
            ("https://a/x", "//b/y", "https://b/y"),
            ("http://a/js/x", "/y", "http://a/y"),
            ("http://a/", "webpack://app/./src/y.ts?1a", "webpack://app/src/y.ts?1a"),
            ("webpack-internal:///./src/y.ts", "webpack:///./src/y.ts", "webpack:///src/y.ts"),
            ("http://a/js/x", "file:///C:/y.ts", "file:///C:/y.ts"),
        ] {
            assert_eq!(join_url(base, url), want, "{base} {url}");
        }
    }
}
