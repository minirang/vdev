//! 콘솔 입력의 자동 완성.

use std::collections::HashMap;

use super::*;

/// 한 번에 보여 줄 후보의 수.
pub const SHOWN: usize = 6;

/// `Object.prototype`에서 온 이름의 묶음 번호.
const COMMON_GROUP: usize = 20;

/// 짧게 쳐도 먼저 나와야 하는 이름.
const COMMON: [&str; 16] = [
    "document",
    "window",
    "console",
    "location",
    "localStorage",
    "sessionStorage",
    "navigator",
    "fetch",
    "JSON",
    "Object",
    "Array",
    "Math",
    "Promise",
    "performance",
    "history",
    "querySelector",
];

const KEYWORDS: [&str; 20] = [
    "await",
    "async",
    "const",
    "let",
    "var",
    "function",
    "return",
    "typeof",
    "instanceof",
    "new",
    "class",
    "delete",
    "throw",
    "true",
    "false",
    "null",
    "undefined",
    "this",
    "for",
    "while",
];

/// 이름과, 객체 자신의 것이면 0이고 멀리서 물려받을수록 커지는 수.
pub type Name = (String, usize);

/// 입력 줄 위에 뜬 목록.
pub struct Completion {
    pub items: Vec<String>,
    pub at: usize,
    /// 바꿔 넣을 글자가 시작하는 바이트 위치.
    pub start: usize,
    /// 직접 골랐다. 그전에는 Enter가 실행이다.
    pub moved: bool,
}

#[derive(Default)]
pub(super) struct Completer {
    pub shown: Option<Completion>,
    /// `.` 앞의 식마다 받아 둔 이름. `None`은 전역.
    names: HashMap<Option<String>, Vec<Name>>,
    pub(super) asked: HashSet<Option<String>>,
    /// 이름을 새로 받기로 할 때마다 늘어난다. 그전에 물은 답은 버린다.
    pub(super) serial: u64,
    /// 마지막으로 키를 누른 뒤에 다시 물은 횟수.
    pub(super) retries: u8,
}

impl Completer {
    /// 값이 바뀌었을 수 있으니 이름을 다시 받게 한다.
    pub fn forget(&mut self) {
        self.names.clear();
        self.asked.clear();
        self.serial += 1;
        self.shown = None;
    }
}

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// 커서 앞에서 완성할 이름의 시작과, 그 앞이 `.`이면 `.` 앞의 식.
/// 문자열, 주석, 백틱 안이거나 식을 알 수 없으면 `None`.
fn target(text: &str) -> Option<(usize, Option<String>)> {
    let code = mask(text)?;
    let start =
        code.rfind(|c| !is_name(c)).map_or(0, |n| n + code[n..].chars().next().map_or(0, char::len_utf8));
    if code[start..].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let Some(before) = code[..start].strip_suffix('.').filter(|b| !b.ends_with("..")) else {
        return (start < code.len()).then_some((start, None));
    };
    let end = before.strip_suffix('?').unwrap_or(before).len();
    let base = &text[expression_start(&code, end)?..end];
    let number = base.chars().all(|c| c.is_ascii_digit());
    (!base.is_empty() && !number).then(|| (start, Some(base.into())))
}

/// 문자열의 내용을 같은 길이의 `x`로 가린다. 문자열이나 주석, 백틱이 끝나지 않았으면 `None`.
fn mask(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // 백틱 안은 로컬 명령일 수 있다.
            '`' => return None,
            '"' | '\'' => {
                out.push(c);
                loop {
                    let inner = chars.next()?;
                    if inner == c {
                        out.push(c);
                        break;
                    }
                    out.push_str(&"x".repeat(inner.len_utf8()));
                    if inner == '\\' {
                        out.push_str(&"x".repeat(chars.next()?.len_utf8()));
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                let line: String = chars.by_ref().take_while(|c| *c != '\n').collect();
                chars.peek()?;
                out.push_str(&" ".repeat(line.len() + 1));
                out.push('\n');
            }
            _ => out.push(c),
        }
    }
    Some(out)
}

/// `end`에서 끝나는 `a.b[0].c()` 같은 식의 시작.
fn expression_start(code: &str, end: usize) -> Option<usize> {
    let mut at = end;
    loop {
        let before = &code[..at];
        match before.chars().next_back()? {
            close @ (')' | ']') => {
                let open = if close == ')' { '(' } else { '[' };
                let mut depth = 0;
                let found = before.char_indices().rev().find(|(_, c)| {
                    depth += i32::from(*c == close) - i32::from(*c == open);
                    depth == 0
                });
                at = found?.0;
                if at == 0 || !code[..at].ends_with(|c: char| is_name(c) || matches!(c, ')' | ']' | '.')) {
                    return Some(at);
                }
                // 옵셔널 호출 `a?.(1)`.
                if let Some(rest) = code[..at].strip_suffix("?.") {
                    at = rest.len();
                }
                continue;
            }
            quote @ ('"' | '\'') => {
                let open = before[..before.len() - 1].rfind(quote)?;
                return Some(open);
            }
            c if is_name(c) => {
                let word = before.rfind(|c| !is_name(c));
                at = word.map_or(0, |n| n + before[n..].chars().next().map_or(0, char::len_utf8));
            }
            _ => return None,
        }
        match code[..at].strip_suffix('.') {
            Some(rest) => at = rest.strip_suffix('?').unwrap_or(rest).len(),
            None => {
                return Some(if code[..at].ends_with("new ") { at - 4 } else { at });
            }
        }
    }
}

impl App {
    pub fn completion(&self) -> Option<&Completion> {
        self.completer.shown.as_ref().filter(|_| self.mode == Mode::Insert)
    }

    /// 목록이 떠 있을 때만 뜻이 있는 키. 나머지는 `None`.
    pub(super) fn choose_completion(&mut self, key: KeyEvent, burst: bool) -> Option<Vec<Effect>> {
        let shown = self.completer.shown.as_mut().filter(|_| !burst)?;
        let ctrl = |c| key.code == KeyCode::Char(c) && key.modifiers == KeyModifiers::CONTROL;
        let last = shown.items.len() - 1;
        match key.code {
            KeyCode::Down => shown.at = if shown.moved { (shown.at + 1).min(last) } else { shown.at },
            _ if ctrl('n') => shown.at = if shown.moved { (shown.at + 1) % (last + 1) } else { shown.at },
            KeyCode::Up if shown.moved => shown.at = shown.at.saturating_sub(1),
            _ if ctrl('p') => shown.at = shown.at.checked_sub(1).unwrap_or(last),
            KeyCode::Tab => return Some(self.accept_completion()),
            KeyCode::Enter if shown.moved => return Some(self.accept_completion()),
            _ => return None,
        }
        shown.moved = true;
        Some(vec![])
    }

    fn accept_completion(&mut self) -> Vec<Effect> {
        if let Some(Completion { items, at, start, .. }) = self.completer.shown.take() {
            self.prompt.complete(start, &items[at]);
        }
        vec![]
    }

    /// 입력한 글자에 맞춰 목록을 다시 만든다.
    pub(super) fn suggest(&mut self) -> Vec<Effect> {
        self.completer.shown = None;
        let (text, cursor) = (self.prompt.text(), self.prompt.cursor());
        if text[cursor..].starts_with(is_name) || self.target.is_none() {
            return vec![];
        }
        let Some((start, base)) = target(&text[..cursor]) else { return vec![] };
        let typed = text[start..cursor].to_string();
        let Some(names) = self.completer.names.get(&base) else {
            // 페이지가 바쁘면 답이 오지 않는다.
            if self.running || !self.completer.asked.insert(base.clone()) {
                return vec![];
            }
            return vec![Effect::Complete { serial: self.completer.serial, base, place: self.place() }];
        };
        let history = self.histories[0].iter().rev().take(50);
        let used: HashSet<&str> = history.flat_map(|line| line.split(|c| !is_name(c))).collect();
        let wanted = typed.to_lowercase();
        let keywords = KEYWORDS.iter().filter(|_| base.is_none()).map(|k| (k.to_string(), 2));
        let all = names.iter().cloned().chain(keywords);
        // 점만 찍었을 때는 모든 객체가 물려받는 이름과 내부 이름을 숨긴다.
        let noise =
            |(name, group): &Name| typed.is_empty() && (*group >= COMMON_GROUP || name.starts_with('_'));
        let fits = |n: &Name| n.0.to_lowercase().starts_with(&wanted) && !noise(n);
        let mut found: Vec<Name> = all.filter(fits).collect();
        // 대소문자까지 맞는 이름이 있으면 그것만 보여 준다.
        if found.iter().any(|(name, _)| name.starts_with(&typed)) {
            found.retain(|(name, _)| name.starts_with(&typed));
        }
        found.sort_by_cached_key(|(name, group)| {
            let familiar = used.contains(name.as_str()) || COMMON.contains(&name.as_str());
            // 밑줄로 시작하는 내부 이름은 직접 찾을 때만 앞에 둔다.
            let inner = name.starts_with('_') && !typed.starts_with('_');
            (inner, !familiar || typed.is_empty(), *group, name.to_lowercase())
        });
        found.dedup_by(|a, b| a.0 == b.0);
        let mut items = Vec::new();
        for (name, _) in found {
            if !items.contains(&name) && items.len() < 200 {
                items.push(name);
            }
        }
        if !items.is_empty() && items != [typed] {
            self.completer.shown = Some(Completion { items, at: 0, start, moved: false });
        }
        vec![]
    }

    pub(super) fn on_completions(
        &mut self,
        serial: u64,
        base: Option<String>,
        names: Option<Vec<Name>>,
    ) -> Vec<Effect> {
        let current = serial == self.completer.serial;
        let Some(names) = names.filter(|_| current) else {
            // 그 사이에 새 문서가 열렸으면 거기서 다시 받는다.
            if current {
                self.completer.asked.remove(&base);
            }
            self.completer.retries += 1;
            let again = self.mode == Mode::Insert && self.completer.retries <= 5;
            return if again { self.suggest() } else { vec![] };
        };
        let plain = |(name, _): &Name| {
            name.chars().all(is_name) && !name.starts_with(|c: char| c.is_ascii_digit()) && !name.is_empty()
        };
        self.completer.names.insert(base, names.into_iter().filter(plain).collect());
        if self.mode == Mode::Insert { self.suggest() } else { vec![] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_to_complete() {
        for (text, want) in [
            ("do", Some((0, None))),
            ("a = do", Some((4, None))),
            ("document.", Some((9, Some("document")))),
            ("x + a.b.cd", Some((8, Some("a.b")))),
            ("a?.b", Some((3, Some("a")))),
            ("f(a, b.c", Some((7, Some("b")))),
            ("f(a)[0].c", Some((8, Some("f(a)[0]")))),
            ("f(')').c", Some((7, Some("f(')')")))),
            ("'한.글'.le", Some((10, Some("'한.글'")))),
            ("new Map().s", Some((10, Some("new Map()")))),
            ("[...ar", Some((4, None))),
            ("[1].m", Some((4, Some("[1]")))),
            ("await a.b", Some((8, Some("a")))),
            ("// x\nab", Some((5, None))),
            ("", None),
            ("a ", None),
            ("1.", None),
            ("12", None),
            ("'do", None),
            ("a // do", None),
            ("}.a", None),
            // 로컬 명령이 든 식은 미리 실행하지 않는다.
            ("sh`ls", None),
            ("sh`ls`.", None),
        ] {
            let want = want.map(|(start, base)| (start, base.map(String::from)));
            assert_eq!(target(text), want, "{text:?}");
        }
    }
}
