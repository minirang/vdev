use std::fmt;

#[derive(Debug, PartialEq)]
pub enum Segment {
    Js(String),
    Sh(String),
}

/// `offset`은 글자 단위 위치다.
#[derive(Debug, PartialEq)]
pub enum TemplateError {
    Unterminated { offset: usize },
    Empty { offset: usize },
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Unterminated { offset } => {
                write!(f, "{}번째 글자의 sh`가 닫히지 않았습니다", offset + 1)
            }
            Self::Empty { offset } => write!(f, "{}번째 글자의 sh`` 안에 명령이 없습니다", offset + 1),
        }
    }
}

/// 직전 토큰. `/`가 나눗셈인지 정규식인지, `sh`가 속성 이름인지 구분하는 데 쓴다.
#[derive(Clone, Copy, PartialEq)]
enum Prev {
    Value,
    Operator,
    Dot,
}

const REGEX_KEYWORDS: [&str; 14] = [
    "return",
    "typeof",
    "case",
    "in",
    "of",
    "delete",
    "void",
    "throw",
    "new",
    "await",
    "yield",
    "do",
    "else",
    "instanceof",
];

/// 구분자가 모두 ASCII라서 바이트 단위로 훑어도 UTF-8 경계가 깨지지 않는다.
pub fn parse(src: &str) -> Result<Vec<Segment>, TemplateError> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut js_start = 0;
    let mut i = 0;
    let mut in_text = false;
    let mut depth = 0usize;
    let mut outer_depths = Vec::new();
    let mut prev = Prev::Operator;

    while i < b.len() {
        if in_text {
            match b[i] {
                b'\\' => i += 2,
                b'`' => {
                    in_text = false;
                    prev = Prev::Value;
                    i += 1;
                }
                b'$' if b.get(i + 1) == Some(&b'{') => {
                    outer_depths.push(depth);
                    depth = 0;
                    in_text = false;
                    prev = Prev::Operator;
                    i += 2;
                }
                _ => i += 1,
            }
            continue;
        }

        let rest = &b[i..];
        match b[i] {
            c if c.is_ascii_whitespace() => i += 1,
            b'/' if rest.starts_with(b"//") => i = line_end(b, i),
            b'/' if rest.starts_with(b"/*") => {
                i = src[i + 2..].find("*/").map_or(b.len(), |n| i + n + 4);
            }
            b'/' => {
                let regex = if prev == Prev::Value { None } else { regex_end(b, i) };
                prev = if regex.is_some() { Prev::Value } else { Prev::Operator };
                i = regex.unwrap_or(i + 1);
            }
            quote @ (b'\'' | b'"') => {
                i = string_end(b, i, quote);
                prev = Prev::Value;
            }
            b'`' => {
                in_text = true;
                i += 1;
            }
            b'{' => {
                depth += 1;
                prev = Prev::Operator;
                i += 1;
            }
            b'}' => {
                if depth > 0 {
                    depth -= 1;
                } else if let Some(outer) = outer_depths.pop() {
                    depth = outer;
                    in_text = true;
                }
                prev = Prev::Value;
                i += 1;
            }
            b')' | b']' => {
                prev = Prev::Value;
                i += 1;
            }
            b'+' | b'-' if rest.get(1) == Some(&b[i]) => {
                prev = Prev::Value;
                i += 2;
            }
            b'.' if rest.starts_with(b"...") => {
                prev = Prev::Operator;
                i += 3;
            }
            b'.' | b'#' => {
                prev = Prev::Dot;
                i += 1;
            }
            c if is_word(c) => {
                let end = i + rest.iter().take_while(|c| is_word(**c)).count();
                let word = &src[i..end];
                if word == "sh" && prev != Prev::Dot && b.get(end) == Some(&b'`') {
                    let offset = || src[..i].chars().count();
                    let (command, next) = shell_text(src, end + 1)
                        .ok_or_else(|| TemplateError::Unterminated { offset: offset() })?;
                    if command.trim().is_empty() {
                        return Err(TemplateError::Empty { offset: offset() });
                    }
                    if js_start < i {
                        out.push(Segment::Js(src[js_start..i].into()));
                    }
                    out.push(Segment::Sh(command));
                    prev = Prev::Value;
                    i = next;
                    js_start = next;
                } else {
                    let keyword = prev != Prev::Dot && REGEX_KEYWORDS.contains(&word);
                    prev = if keyword { Prev::Operator } else { Prev::Value };
                    i = end;
                }
            }
            _ => {
                prev = Prev::Operator;
                i += 1;
            }
        }
    }

    if js_start < b.len() {
        out.push(Segment::Js(src[js_start..].into()));
    }
    Ok(out)
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

fn line_end(b: &[u8], from: usize) -> usize {
    b[from..].iter().position(|c| *c == b'\n').map_or(b.len(), |n| from + n)
}

fn string_end(b: &[u8], start: usize, quote: u8) -> usize {
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'\n' => return i,
            c if c == quote => return i + 1,
            _ => i += 1,
        }
    }
    b.len()
}

/// 같은 줄에서 닫히지 않으면 정규식이 아니라 나눗셈이다.
fn regex_end(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'\n' => return None,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

/// 셸 명령과 닫는 백틱 다음 위치. `` \` ``만 특별하고 나머지는 셸에 그대로 넘긴다.
fn shell_text(src: &str, start: usize) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut chars = src[start..].char_indices().peekable();
    while let Some((n, c)) = chars.next() {
        match c {
            '`' => return Some((out, start + n + 1)),
            '\\' if chars.next_if(|(_, c)| *c == '`').is_some() => out.push('`'),
            _ => out.push(c),
        }
    }
    None
}

pub fn js_string_literal(s: &str) -> String {
    serde_json::Value::from(s).to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn js(s: &str) -> Segment {
        Segment::Js(s.into())
    }

    fn sh(s: &str) -> Segment {
        Segment::Sh(s.into())
    }

    #[test]
    fn substitutes_in_code() {
        let cases = [
            ("JSON.parse(sh`cat a.json`)", vec![js("JSON.parse("), sh("cat a.json"), js(")")]),
            ("[...sh`ls`]", vec![js("[..."), sh("ls"), js("]")]),
            ("`a ${sh`ls`} b`", vec![js("`a ${"), sh("ls"), js("} b`")]),
            ("`${{a:`${sh`ls`}`}.a}`", vec![js("`${{a:`${"), sh("ls"), js("}`}.a}`")]),
            ("a / 2 + sh`ls` / 2", vec![js("a / 2 + "), sh("ls"), js(" / 2")]),
            ("a++ / 2 + sh`ls` / 2", vec![js("a++ / 2 + "), sh("ls"), js(" / 2")]),
            ("/'/.test(sh`ls`)", vec![js("/'/.test("), sh("ls"), js(")")]),
            ("'한글' + sh`a` + sh`b`", vec![js("'한글' + "), sh("a"), js(" + "), sh("b")]),
            ("// 주석\nsh`ls`", vec![js("// 주석\n"), sh("ls")]),
        ];
        for (src, want) in cases {
            assert_eq!(parse(src).unwrap(), want, "{src}");
        }
    }

    #[test]
    fn ignores_non_code_and_other_identifiers() {
        for src in [
            "'sh`x`'",
            "\"sh`x`\"",
            "'it\\'s sh`x`'",
            "// sh`x`",
            "/* sh`x` */",
            "`text sh\\`x\\``",
            "/sh`x`/.test(a)",
            "return /[/]sh`x`/",
            "obj.sh`x`",
            "obj . sh`x`",
            "this.#sh`x`",
            "push`x`",
            "$sh`x`",
            "한sh`x`",
            "sh('x')",
            "",
        ] {
            let want = if src.is_empty() { vec![] } else { vec![js(src)] };
            assert_eq!(parse(src).unwrap(), want, "{src}");
        }
    }

    #[test]
    fn passes_shell_text_through() {
        assert_eq!(
            parse("sh`echo ${HOME} \\`date\\` 'C:\\tmp' 한글`").unwrap(),
            vec![sh("echo ${HOME} `date` 'C:\\tmp' 한글")]
        );
    }

    #[test]
    fn reports_errors() {
        assert_eq!(parse("1+sh`ls"), Err(TemplateError::Unterminated { offset: 2 }));
        assert_eq!(parse("sh`dir C:\\`"), Err(TemplateError::Unterminated { offset: 0 }));
        assert_eq!(parse("한+sh` `"), Err(TemplateError::Empty { offset: 2 }));
    }

    #[test]
    fn escapes_literals() {
        assert_eq!(
            js_string_literal("a\"b\\\n한\u{2028}\u{2029}\0`${x}"),
            "\"a\\\"b\\\\\\n한\\u2028\\u2029\\u0000`${x}\""
        );
    }
}
