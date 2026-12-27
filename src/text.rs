//! 페이지에서 온 문자열을 터미널에 안전하게 보여 주기 위한 변환.

use serde_json::Value;
use unicode_width::UnicodeWidthChar;

/// 한 줄로 만들고, 터미널을 조작하거나 글자 순서를 뒤집을 수 있는 문자를 바꾼다.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => out.push_str("  "),
            '\n' => out.push('⏎'),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => out.push('\u{fffd}'),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// 줄마다 `clean`하고 화면 폭에 맞춰 나눈다.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in s.split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for c in clean(line.strip_suffix('\r').unwrap_or(line)).chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(c);
            used += w;
        }
        lines.push(current);
    }
    lines
}

/// JSON 객체나 배열이면 들여쓴다. 숫자 정밀도와 키 순서를 지키려고 값은 원문 그대로 옮긴다.
pub fn pretty_json(s: &str) -> Option<String> {
    let s = s.trim();
    if !s.starts_with(['{', '[']) || serde_json::from_str::<Value>(s).is_err() {
        return None;
    }
    let mut out = String::with_capacity(s.len() * 2);
    let mut depth = 0;
    let mut chars = s.chars().filter(|c| !c.is_ascii_control()).peekable();
    let newline = |out: &mut String, depth: usize| {
        out.push('\n');
        out.push_str(&"  ".repeat(depth));
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push(c);
                while let Some(c) = chars.next() {
                    out.push(c);
                    match c {
                        '\\' => out.extend(chars.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '{' | '[' => {
                out.push(c);
                while chars.next_if_eq(&' ').is_some() {}
                if let Some(close) = chars.next_if(|c| matches!(c, '}' | ']')) {
                    out.push(close);
                } else {
                    depth += 1;
                    newline(&mut out, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                newline(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                newline(&mut out, depth);
            }
            ':' => out.push_str(": "),
            ' ' => {}
            c => out.push(c),
        }
    }
    Some(out)
}

pub fn human_size(bytes: u64) -> String {
    match bytes {
        0..1000 => format!("{bytes} B"),
        1000..1_000_000 => format!("{:.1} kB", bytes as f64 / 1e3),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_control_characters() {
        assert_eq!(clean("a\tb\r\nc\x1b[2J\x07한글\u{202e}"), "a  b⏎c�[2J�한글�");
    }

    #[test]
    fn wraps_by_display_width() {
        assert_eq!(wrap("한글abc\n\nx\ty\x1b\r\n", 5), ["한글a", "bc", "", "x  y�", ""]);
        assert_eq!(wrap("한글", 1), ["한", "글"]);
        assert_eq!(wrap("", 10), [""]);
    }

    #[test]
    fn indents_json_without_changing_values() {
        let source = r#"{"b":[1,{"a":"x,{\"}"}],"n":12345678901234567890123.10,"e":{},"l":[ ]}"#;
        let want = r#"{
  "b": [
    1,
    {
      "a": "x,{\"}"
    }
  ],
  "n": 12345678901234567890123.10,
  "e": {},
  "l": []
}"#;
        assert_eq!(pretty_json(source).as_deref(), Some(want));
        assert_eq!(pretty_json("{oops"), None);
        assert_eq!(pretty_json("<html>"), None);
    }
}
