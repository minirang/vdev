//! 여러 줄 편집기의 Vim 키.

use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::keys::from_hangul;
use super::line::LineEdit;

const MAX_UNDO: usize = 200;

/// 편집기가 처리할 수 없어서 부른 쪽이 해야 하는 일.
#[derive(Debug, PartialEq)]
pub enum Ask {
    Nothing,
    /// 적용하고 닫는다.
    Save,
    /// 고친 것이 없을 때만 닫는다.
    Close,
    /// 고친 것을 버리고 닫는다.
    Discard,
    Problem(String),
}

#[derive(Default)]
pub struct Vim {
    pub inserting: bool,
    /// `:`이나 `/`로 시작하는 아래쪽 입력 줄.
    pub command: Option<(char, LineEdit)>,
    count: String,
    /// `d`, `c`, `y`와 그 앞의 횟수.
    operator: Option<(char, usize)>,
    /// `g`, `f`, `r`, `i`처럼 다음 글자를 기다리는 키.
    waiting: Option<char>,
    register: String,
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    /// 입력 모드에 들어가기 전. 나올 때까지를 한 번에 되돌린다.
    before: Option<(String, usize)>,
    /// `.`으로 되풀이할 키.
    change: Vec<KeyEvent>,
    recorded: Vec<KeyEvent>,
    replaying: bool,
    search: String,
}

/// 움직임이 닿는 곳. 연산자는 커서부터 거기까지를 다룬다.
struct Reach {
    to: usize,
    /// 닿은 글자까지 포함한다.
    inclusive: bool,
    linewise: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Space,
    Word,
    Mark,
}

fn class(c: char) -> Class {
    match c {
        c if c.is_whitespace() => Class::Space,
        c if c.is_alphanumeric() || c == '_' => Class::Word,
        _ => Class::Mark,
    }
}

fn next(text: &str, at: usize) -> usize {
    at + text[at..].chars().next().map_or(0, char::len_utf8)
}

fn previous(text: &str, at: usize) -> usize {
    text[..at].char_indices().next_back().map_or(0, |(n, _)| n)
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |n| at + n)
}

fn first_word(text: &str, at: usize) -> usize {
    let start = line_start(text, at);
    let line = &text[start..line_end(text, at)];
    start + line.find(|c: char| !c.is_whitespace()).unwrap_or(line.len())
}

fn char_at(text: &str, at: usize) -> Option<char> {
    text[at..].chars().next()
}

fn word_forward(text: &str, mut at: usize) -> usize {
    let Some(start) = char_at(text, at).map(class) else { return at };
    while start != Class::Space && char_at(text, at).is_some_and(|c| class(c) == start) {
        at = next(text, at);
    }
    while char_at(text, at).is_some_and(char::is_whitespace) {
        at = next(text, at);
        // 빈 줄도 단어로 친다.
        if text[..at].ends_with("\n\n") || char_at(text, at) == Some('\n') && text[..at].ends_with('\n') {
            break;
        }
    }
    at
}

fn word_back(text: &str, mut at: usize) -> usize {
    at = previous(text, at);
    while at > 0 && char_at(text, at).is_some_and(char::is_whitespace) {
        at = previous(text, at);
    }
    let Some(kind) = char_at(text, at).map(class) else { return at };
    while at > 0 && text[..at].chars().next_back().is_some_and(|c| class(c) == kind) {
        at = previous(text, at);
    }
    at
}

fn word_end(text: &str, mut at: usize) -> usize {
    at = next(text, at);
    while char_at(text, at).is_some_and(char::is_whitespace) {
        at = next(text, at);
    }
    let Some(kind) = char_at(text, at).map(class) else { return previous(text, text.len()) };
    while char_at(text, next(text, at)).is_some_and(|c| class(c) == kind) {
        at = next(text, at);
    }
    at
}

/// `iw`, `a"`, `i(` 같은 범위.
fn object(text: &str, at: usize, around: bool, key: char) -> Option<Range<usize>> {
    let (open, close) = match key {
        'w' => {
            let kind = class(char_at(text, at).filter(|c| *c != '\n')?);
            let same = |c: char| class(c) == kind && c != '\n';
            let start = text[..at].rfind(|c| !same(c)).map_or(0, |n| next(text, n));
            let end = text[at..].find(|c| !same(c)).map_or(text.len(), |n| at + n);
            let space = |c: char| c.is_whitespace() && c != '\n';
            let after = text[end..].find(|c| !space(c)).map_or(text.len(), |n| end + n);
            return Some(start..if around { after } else { end });
        }
        '"' | '\'' | '`' => {
            let (start, end) = (line_start(text, at), line_end(text, at));
            let marks: Vec<usize> = text[start..end].match_indices(key).map(|(n, _)| start + n).collect();
            let pair = marks.as_chunks::<2>().0.iter().find(|[_, close]| *close >= at)?;
            return Some(if around { pair[0]..pair[1] + 1 } else { pair[0] + 1..pair[1] });
        }
        '(' | ')' | 'b' => ('(', ')'),
        '{' | '}' | 'B' => ('{', '}'),
        '[' | ']' => ('[', ']'),
        '<' | '>' => ('<', '>'),
        't' => {
            let start =
                text[..next(text, at)].rfind('>').or_else(|| text[at..].find('>').map(|n| at + n))? + 1;
            let end = start + text[start..].find('<')?;
            return (!around).then_some(start..end);
        }
        _ => return None,
    };
    let mut depth = 0;
    let start = text[..at].char_indices().rev().find(|(_, c)| {
        depth += i32::from(*c == close) - i32::from(*c == open);
        depth < 0
    });
    let start = if char_at(text, at) == Some(open) { at } else { start?.0 };
    let mut depth = 0;
    let end = text[start..].char_indices().find(|(_, c)| {
        depth += i32::from(*c == open) - i32::from(*c == close);
        depth == 0
    })?;
    let end = start + end.0;
    Some(if around { start..end + 1 } else { start + 1..end })
}

impl Vim {
    /// 아래쪽에 보일, 아직 끝나지 않은 키.
    pub fn pending(&self) -> String {
        let (operator, times) = self.operator.map_or((String::new(), 1), |(c, n)| (c.to_string(), n));
        let times = if times > 1 { times.to_string() } else { String::new() };
        format!("{times}{operator}{}{}", self.count, self.waiting.map(String::from).unwrap_or_default())
    }

    pub fn feed(&mut self, line: &mut LineEdit, key: KeyEvent, width: usize, page: usize) -> Ask {
        let ask = if self.command.is_some() {
            self.feed_command(line, key)
        } else if self.inserting {
            self.feed_insert(line, key, width, page);
            Ask::Nothing
        } else {
            self.feed_normal(line, key, width, page)
        };
        if !self.inserting {
            self.keep_on_character(line);
        }
        ask
    }

    /// 붙여넣은 글자. 명령으로 읽지 않는다.
    pub fn paste(&mut self, line: &mut LineEdit, text: &str) {
        match &mut self.command {
            Some((_, command)) => command.insert(&text.replace(['\r', '\n'], " ")),
            None => {
                if !self.inserting {
                    self.remember(line);
                }
                line.insert(text);
            }
        }
    }

    /// 노멀 모드의 커서는 줄 끝을 지나지 않는다.
    fn keep_on_character(&self, line: &mut LineEdit) {
        let (text, at) = (line.text(), line.cursor());
        if at == line_end(text, at) && at > line_start(text, at) {
            line.move_to(previous(text, at));
        }
    }

    fn remember(&mut self, line: &LineEdit) {
        self.push_undo((line.text().into(), line.cursor()));
    }

    fn push_undo(&mut self, state: (String, usize)) {
        self.redo.clear();
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(state);
    }

    fn insert(&mut self, line: &LineEdit) {
        self.before.get_or_insert_with(|| (line.text().into(), line.cursor()));
        self.inserting = true;
    }

    fn feed_insert(&mut self, line: &mut LineEdit, key: KeyEvent, width: usize, page: usize) {
        if !self.replaying {
            self.recorded.push(key);
        }
        let ctrl =
            key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.leave_insert(line),
            KeyCode::Char(c) if ctrl && from_hangul(c, false) == 'c' => self.leave_insert(line),
            KeyCode::Enter => {
                let start = line_start(line.text(), line.cursor());
                let indent = &line.text()[start..first_word(line.text(), line.cursor()).min(line.cursor())];
                let indent = format!("\n{indent}");
                line.insert(&indent);
            }
            KeyCode::Tab => line.insert("  "),
            KeyCode::Up => line.move_rows(-1, width),
            KeyCode::Down => line.move_rows(1, width),
            KeyCode::PageUp => line.move_rows(-(page as isize), width),
            KeyCode::PageDown => line.move_rows(page as isize, width),
            _ => {
                line.feed(key, false);
            }
        }
    }

    fn leave_insert(&mut self, line: &mut LineEdit) {
        self.inserting = false;
        if let Some(before) = self.before.take()
            && before.0 != line.text()
        {
            self.push_undo(before);
        }
        if line.cursor() > line_start(line.text(), line.cursor()) {
            line.move_to(previous(line.text(), line.cursor()));
        }
        self.finish_change();
    }

    fn finish_change(&mut self) {
        if !self.replaying {
            self.change = std::mem::take(&mut self.recorded);
        }
    }

    fn feed_command(&mut self, line: &mut LineEdit, key: KeyEvent) -> Ask {
        let Some((sign, command)) = &mut self.command else { return Ask::Nothing };
        let empty = key.code == KeyCode::Backspace && command.text().is_empty();
        let interrupt = key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('c');
        if key.code == KeyCode::Esc || empty || interrupt {
            self.command = None;
            return Ask::Nothing;
        }
        if key.code != KeyCode::Enter {
            command.feed(key, false);
            return Ask::Nothing;
        }
        let (sign, text) = (*sign, command.take());
        self.command = None;
        if sign == '/' {
            if !text.is_empty() {
                self.search = text;
            }
            return self.find(line, true);
        }
        match text.trim() {
            "" => Ask::Nothing,
            "w" | "wq" | "x" | "w!" | "wq!" | "x!" => Ask::Save,
            "q" => Ask::Close,
            "q!" => Ask::Discard,
            number if number.parse::<usize>().is_ok() => {
                let number = number.parse().unwrap_or(1);
                line.move_to(nth_line(line.text(), number));
                Ask::Nothing
            }
            other => Ask::Problem(format!("알 수 없는 명령입니다: {other}. :w 적용, :q 닫기, :q! 버리기")),
        }
    }

    fn find(&mut self, line: &mut LineEdit, forward: bool) -> Ask {
        let (text, wanted) = (line.text().to_lowercase(), self.search.to_lowercase());
        // 소문자로 바꾸면 길이가 달라지는 글자가 있으면 그대로 찾는다.
        let same = text.len() == line.text().len();
        let (text, wanted) = if same { (text, wanted) } else { (line.text().into(), self.search.clone()) };
        if wanted.is_empty() {
            return Ask::Problem("검색어가 없습니다. /로 검색하세요".into());
        }
        let at = line.cursor();
        let after = next(&text, at);
        let found = match forward {
            true => text[after..].find(&wanted).map(|n| after + n).or_else(|| text.find(&wanted)),
            false => text[..at].rfind(&wanted).or_else(|| text.rfind(&wanted)),
        };
        match found {
            Some(at) => {
                line.move_to(at);
                Ask::Nothing
            }
            None => Ask::Problem(format!("찾을 수 없습니다: {}", self.search)),
        }
    }

    fn feed_normal(&mut self, line: &mut LineEdit, key: KeyEvent, width: usize, page: usize) -> Ask {
        let waiting = self.waiting.take();
        let literal = matches!(waiting, Some('f' | 't' | 'F' | 'T' | 'r'));
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let ctrl =
            key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        let c = match key.code {
            KeyCode::Char(c) if literal => c,
            KeyCode::Char(c) => from_hangul(c, shift),
            KeyCode::Esc => {
                let busy = !self.pending().is_empty() || waiting.is_some();
                self.reset();
                return if busy { Ask::Nothing } else { Ask::Close };
            }
            KeyCode::Left | KeyCode::Backspace => 'h',
            KeyCode::Right => 'l',
            KeyCode::Up => 'k',
            KeyCode::Down => 'j',
            KeyCode::Home => '0',
            KeyCode::End => '$',
            KeyCode::Delete => 'x',
            KeyCode::Enter => '+',
            KeyCode::PageUp | KeyCode::PageDown => {
                let down = key.code == KeyCode::PageDown;
                line.move_rows(if down { page as isize } else { -(page as isize) }, width);
                self.reset();
                return Ask::Nothing;
            }
            _ => return Ask::Nothing,
        };
        if ctrl {
            let busy = !self.pending().is_empty();
            let count = self.take_count();
            self.reset();
            match c {
                'd' => line.move_rows((page / 2).max(1) as isize, width),
                'u' => line.move_rows(-((page / 2).max(1) as isize), width),
                'f' => line.move_rows(page as isize, width),
                'b' => line.move_rows(-(page as isize), width),
                'r' => (0..count).for_each(|_| self.travel(line, false)),
                'c' if !busy => return Ask::Close,
                _ => {}
            }
            return Ask::Nothing;
        }
        if c.is_ascii_digit() && !literal && waiting.is_none() && (c != '0' || !self.count.is_empty()) {
            self.count.push(c);
            self.count.truncate(5);
            return Ask::Nothing;
        }
        if !self.replaying {
            if self.operator.is_none() && waiting.is_none() {
                self.recorded.clear();
                let digits = self.count.chars().map(|d| KeyEvent::from(KeyCode::Char(d)));
                self.recorded.extend(digits);
            }
            self.recorded.push(key);
        }
        if let Some(first) = waiting {
            return self.second(line, first, c);
        }
        if let Some((operator, _)) = self.operator {
            if c == operator {
                let count = self.take_count();
                self.whole_lines(line, operator, count);
                return Ask::Nothing;
            }
            if matches!(c, 'i' | 'a') {
                self.waiting = Some(c);
                return Ask::Nothing;
            }
        }
        match c {
            'g' | 'f' | 't' | 'F' | 'T' | 'r' | 'Z' => {
                self.waiting = Some(c);
                return Ask::Nothing;
            }
            'd' | 'c' | 'y' if self.operator.is_none() => {
                self.operator = Some((c, self.count.parse().unwrap_or(1)));
                self.count.clear();
                return Ask::Nothing;
            }
            _ => {}
        }
        // `j`와 `k`만 움직일 때는 접힌 줄을 따로 센다.
        if self.operator.is_none() && matches!(c, 'j' | 'k') {
            let count = self.take_count() as isize;
            line.move_rows(if c == 'j' { count } else { -count }, width);
            return Ask::Nothing;
        }
        if let Some(reach) = self.motion(line.text(), line.cursor(), c) {
            self.go(line, reach);
            return Ask::Nothing;
        }
        if self.operator.is_some() {
            self.reset();
            return Ask::Nothing;
        }
        self.command_key(line, c)
    }

    fn take_count(&mut self) -> usize {
        let count = std::mem::take(&mut self.count).parse().unwrap_or(1);
        count * self.operator.map_or(1, |(_, n)| n)
    }

    fn reset(&mut self) {
        self.count.clear();
        self.operator = None;
        self.waiting = None;
    }

    fn motion(&mut self, text: &str, at: usize, c: char) -> Option<Reach> {
        let explicit = self.count.parse::<usize>().ok();
        let times = explicit.unwrap_or(1) * self.operator.map_or(1, |(_, n)| n);
        let repeat = |step: &dyn Fn(usize) -> usize| (0..times).fold(at, |at, _| step(at));
        let exclusive = |to| Some(Reach { to, inclusive: false, linewise: false });
        let (start, end) = (line_start(text, at), line_end(text, at));
        let reach = match c {
            'h' => exclusive(repeat(&|n| previous(text, n).max(start))),
            'l' | ' ' => exclusive(repeat(&|n| next(text, n).min(end))),
            'j' | '+' | 'k' | '-' => {
                let down = matches!(c, 'j' | '+');
                let step = |n: usize| match down {
                    true => Some(line_end(text, n)).filter(|n| *n < text.len()).map_or(n, |n| n + 1),
                    false => line_start(text, n).checked_sub(1).map_or(n, |n| line_start(text, n)),
                };
                Some(Reach { to: first_word(text, repeat(&step)), inclusive: false, linewise: true })
            }
            'w' | 'W' => {
                let to = repeat(&|n| word_forward(text, n));
                // `cw`는 `ce`와 같고, `dw`는 줄바꿈을 지우지 않는다.
                match self.operator {
                    Some(('c', _)) if char_at(text, at).is_some_and(|c| !c.is_whitespace()) => {
                        let first = word_end_here(text, at);
                        let to = (1..times).fold(first, |n, _| word_end(text, n));
                        Some(Reach { to, inclusive: true, linewise: false })
                    }
                    Some(_) if text[at..to].contains('\n') => {
                        let last = text[..to].trim_end_matches(char::is_whitespace).len().max(at);
                        exclusive(if last > end { last } else { end })
                    }
                    _ => exclusive(to),
                }
            }
            'b' | 'B' => exclusive(repeat(&|n| word_back(text, n))),
            'e' | 'E' => Some(Reach { to: repeat(&|n| word_end(text, n)), inclusive: true, linewise: false }),
            '0' => exclusive(start),
            '^' | '_' => exclusive(first_word(text, at)),
            '$' => exclusive(end),
            'G' => {
                let to = explicit.map_or(line_start(text, text.len()), |n| nth_line(text, n));
                Some(Reach { to: first_word(text, to), inclusive: false, linewise: true })
            }
            '{' => {
                exclusive(repeat(&|n| text[..n].trim_end_matches('\n').rfind("\n\n").map_or(0, |n| n + 1)))
            }
            '}' => exclusive(repeat(&|n| {
                let from = n + text[n..].len() - text[n..].trim_start_matches('\n').len();
                text[from..].find("\n\n").map_or(text.len(), |n| from + n + 1)
            })),
            '%' => {
                let found = text[at..end].find(['(', ')', '[', ']', '{', '}']).map(|n| at + n);
                found.and_then(|n| matching(text, n)).map(|to| Reach { to, inclusive: true, linewise: false })
            }
            _ => return None,
        };
        self.count.clear();
        reach.or(Some(Reach { to: at, inclusive: false, linewise: false }))
    }

    /// 두 글자로 된 키의 둘째 글자.
    fn second(&mut self, line: &mut LineEdit, first: char, c: char) -> Ask {
        let (text, at) = (line.text(), line.cursor());
        match (first, c) {
            ('Z', 'Z') => return Ask::Save,
            ('Z', 'Q') => return Ask::Discard,
            ('g', 'g') => {
                let number = self.count.parse().unwrap_or(1);
                self.count.clear();
                let to = first_word(text, nth_line(text, number));
                self.go(line, Reach { to, inclusive: false, linewise: true });
            }
            ('i' | 'a', _) => {
                let range = object(text, at, first == 'a', c);
                let operator = self.operator.take();
                self.count.clear();
                if let (Some(range), Some((operator, _))) = (range, operator) {
                    self.operate(line, operator, range, false);
                }
            }
            ('f' | 't' | 'F' | 'T', _) => {
                let count = self.take_count();
                let (start, end) = (line_start(text, at), line_end(text, at));
                let forward = matches!(first, 'f' | 't');
                let found = match forward {
                    true => {
                        let from = next(text, at).min(end);
                        text[from..end].match_indices(c).nth(count - 1).map(|(n, _)| from + n)
                    }
                    false => text[start..at].rmatch_indices(c).nth(count - 1).map(|(n, _)| start + n),
                };
                match found {
                    Some(to) => {
                        let to = match first {
                            't' => previous(text, to),
                            'T' => next(text, to),
                            _ => to,
                        };
                        self.go(line, Reach { to, inclusive: forward, linewise: false });
                    }
                    None => self.reset(),
                }
            }
            ('r', _) => {
                let count = self.take_count();
                let end = (0..count).fold(at, |n, _| next(text, n));
                if text[at..end].chars().count() == count && end <= line_end(text, at) {
                    self.remember(line);
                    line.replace(at..end, &c.to_string().repeat(count));
                    line.move_to(at + c.len_utf8() * (count - 1));
                    self.finish_change();
                }
            }
            _ => self.reset(),
        }
        Ask::Nothing
    }

    /// 움직이거나, 기다리던 연산자를 거기까지 적용한다.
    fn go(&mut self, line: &mut LineEdit, reach: Reach) {
        let Some((operator, _)) = self.operator.take() else {
            line.move_to(reach.to);
            return;
        };
        let (text, at) = (line.text(), line.cursor());
        let (from, to) = (at.min(reach.to), at.max(reach.to));
        let range = match (reach.linewise, reach.inclusive) {
            (true, _) => line_start(text, from)..line_end(text, to),
            (_, true) => from..next(text, to),
            _ => from..to,
        };
        self.operate(line, operator, range, reach.linewise);
    }

    fn whole_lines(&mut self, line: &mut LineEdit, operator: char, count: usize) {
        self.operator = None;
        let (text, at) = (line.text(), line.cursor());
        let more = |n: usize, _| if n < text.len() { line_end(text, n + 1) } else { n };
        let end = (1..count).fold(line_end(text, at), more);
        self.operate(line, operator, line_start(text, at)..end, true);
    }

    fn operate(&mut self, line: &mut LineEdit, operator: char, range: Range<usize>, linewise: bool) {
        let text = line.text();
        self.register = text[range.clone()].into();
        if linewise {
            self.register.push('\n');
        }
        match operator {
            'y' => {
                // 줄 단위로 복사하면 커서는 그대로 있는다.
                line.move_to(if linewise { line.cursor().min(range.end) } else { range.start });
                return;
            }
            'c' => {
                // 줄을 바꿀 때 들여쓰기는 남긴다.
                let start = if linewise { first_word(text, range.start).min(range.end) } else { range.start };
                self.insert(line);
                line.replace(start..range.end, "");
                return;
            }
            _ => {}
        }
        self.remember(line);
        let text = line.text();
        let range = match linewise {
            true if range.end < text.len() => range.start..range.end + 1,
            true => range.start.saturating_sub(1)..range.end,
            false => range,
        };
        let start = range.start;
        line.replace(range, "");
        if linewise {
            line.move_to(first_word(line.text(), start.min(line.text().len())));
        }
        self.finish_change();
    }

    fn command_key(&mut self, line: &mut LineEdit, c: char) -> Ask {
        let count = self.take_count();
        let (text, at) = (line.text(), line.cursor());
        let (start, end) = (line_start(text, at), line_end(text, at));
        let run =
            |vim: &mut Vim, line: &mut LineEdit, operator, range| vim.operate(line, operator, range, false);
        match c {
            ':' | '/' => self.command = Some((c, LineEdit::default())),
            'n' | 'N' => return self.find(line, c == 'n'),
            'i' => self.insert(line),
            'a' => {
                self.insert(line);
                line.move_to(next(line.text(), at).min(end));
            }
            'I' => {
                self.insert(line);
                line.move_to(first_word(line.text(), at));
            }
            'A' => {
                self.insert(line);
                line.move_to(end);
            }
            'o' | 'O' => {
                self.insert(line);
                let indent = text_indent(line.text(), at);
                if c == 'o' {
                    line.move_to(end);
                    line.insert(&format!("\n{indent}"));
                } else {
                    line.move_to(start);
                    line.insert(&format!("{indent}\n"));
                    line.move_to(start + indent.len());
                }
            }
            'x' | 's' if at < end || c == 's' => {
                let to = (0..count).fold(at, |n, _| next(text, n).min(end));
                run(self, line, if c == 'x' { 'd' } else { 'c' }, at..to);
            }
            'X' if at > start => {
                let from = (0..count).fold(at, |n, _| previous(text, n).max(start));
                run(self, line, 'd', from..at);
            }
            'D' => run(self, line, 'd', at..end),
            'C' => run(self, line, 'c', at..end),
            'S' => self.whole_lines(line, 'c', count),
            'Y' => self.whole_lines(line, 'y', count),
            'J' if end < text.len() => {
                self.remember(line);
                for _ in 1..count.max(2) {
                    let end = line_end(line.text(), at);
                    if end == line.text().len() {
                        break;
                    }
                    let to = first_word(line.text(), end + 1);
                    line.replace(end..to, " ");
                    line.move_to(end);
                }
                self.finish_change();
            }
            '~' if at < end => {
                self.remember(line);
                let to = (0..count).fold(at, |n, _| next(line.text(), n).min(end));
                let flip = |c: char| match c.is_uppercase() {
                    true => c.to_lowercase().collect::<String>(),
                    false => c.to_uppercase().collect(),
                };
                let flipped: String = line.text()[at..to].chars().map(flip).collect();
                line.replace(at..to, &flipped);
                self.finish_change();
            }
            'p' | 'P' if !self.register.is_empty() => self.put(line, c == 'p', count),
            'u' => (0..count).for_each(|_| self.travel(line, true)),
            '.' if !self.replaying => {
                let keys = self.change.clone();
                self.replaying = true;
                keys.into_iter().for_each(|key| _ = self.feed(line, key, usize::MAX, 1));
                self.replaying = false;
            }
            _ => {}
        }
        Ask::Nothing
    }

    fn put(&mut self, line: &mut LineEdit, after: bool, count: usize) {
        self.remember(line);
        let (text, at) = (line.text(), line.cursor());
        let content = self.register.repeat(count);
        if let Some(lines) = content.strip_suffix('\n') {
            let to = if after {
                let end = line_end(text, at);
                line.move_to(end);
                line.insert(&format!("\n{lines}"));
                end + 1
            } else {
                let start = line_start(text, at);
                line.move_to(start);
                line.insert(&content);
                start
            };
            line.move_to(first_word(line.text(), to));
        } else {
            let to = if after { next(text, at).min(line_end(text, at)) } else { at };
            line.move_to(to);
            line.insert(&content);
            line.move_to(previous(line.text(), line.cursor()));
        }
        self.finish_change();
    }

    fn travel(&mut self, line: &mut LineEdit, back: bool) {
        let (from, to) = match back {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        if let Some((text, cursor)) = from.pop() {
            to.push((line.text().into(), cursor));
            line.set(&text);
            line.move_to(cursor);
        }
    }
}

fn text_indent(text: &str, at: usize) -> String {
    text[line_start(text, at)..first_word(text, at)].into()
}

/// 커서가 있는 단어의 끝. 이미 끝이면 그 자리다.
fn word_end_here(text: &str, mut at: usize) -> usize {
    let kind = char_at(text, at).map(class);
    while char_at(text, next(text, at)).map(class) == kind && next(text, at) < text.len() {
        at = next(text, at);
    }
    at
}

fn nth_line(text: &str, number: usize) -> usize {
    let starts = std::iter::once(0).chain(text.match_indices('\n').map(|(n, _)| n + 1));
    starts.take(number.max(1)).last().unwrap_or(0)
}

fn matching(text: &str, at: usize) -> Option<usize> {
    let c = char_at(text, at)?;
    let pair = |c| match c {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        ')' => '(',
        ']' => '[',
        _ => '{',
    };
    let other = pair(c);
    let mut depth = 0;
    let mut closes = |found: char| {
        depth += i32::from(found == c) - i32::from(found == other);
        depth == 0
    };
    match matches!(c, '(' | '[' | '{') {
        true => text[at..].char_indices().find(|(_, c)| closes(*c)).map(|(n, _)| at + n),
        false => text[..at + 1].char_indices().rev().find(|(_, c)| closes(*c)).map(|(n, _)| n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> LineEdit {
        let mut line = LineEdit::default();
        line.multiline = true;
        line
    }

    /// `|`가 커서다. 키를 보내고 커서를 표시한 텍스트를 돌려준다.
    fn run(before: &str, keys: &str) -> String {
        let mut line = editor();
        line.set(&before.replace('|', ""));
        line.move_to(before.find('|').unwrap());
        let mut vim = Vim::default();
        type_keys(&mut vim, &mut line, keys);
        let mut out = line.text().to_string();
        out.insert(line.cursor(), '|');
        out
    }

    fn type_keys(vim: &mut Vim, line: &mut LineEdit, keys: &str) -> Ask {
        let mut last = Ask::Nothing;
        for c in keys.chars() {
            let key = match c {
                '⎋' => KeyEvent::from(KeyCode::Esc),
                '⏎' => KeyEvent::from(KeyCode::Enter),
                '⌫' => KeyEvent::from(KeyCode::Backspace),
                '®' => KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                c => KeyEvent::from(KeyCode::Char(c)),
            };
            last = vim.feed(line, key, 80, 10);
        }
        last
    }

    #[test]
    fn moves() {
        for (before, keys, after) in [
            ("|foo bar.baz\nx", "w", "foo |bar.baz\nx"),
            ("|foo bar.baz\nx", "3w", "foo bar.|baz\nx"),
            ("foo bar.|baz\nx", "w", "foo bar.baz\n|x"),
            ("foo ba|r", "bb", "|foo bar"),
            ("|foo bar", "ee", "foo ba|r"),
            ("  fo|o", "0", "|  foo"),
            ("  fo|o", "^", "  |foo"),
            ("|foo", "$", "fo|o"),
            ("|foo", "llllll", "fo|o"),
            ("a\nb|c\nd", "gg", "|a\nbc\nd"),
            ("|a\nb\n  d", "G", "a\nb\n  |d"),
            ("|a\nb\nc", "2G", "a\n|b\nc"),
            ("|a\nb\nc", ":3⏎", "a\nb\n|c"),
            ("|a, b, c", "2f,", "a, b|, c"),
            ("a, b, |c", "T,", "a, b,| c"),
            ("f|(a, (b))", "%", "f(a, (b)|)"),
            ("f(a, (b)|)", "%", "f|(a, (b))"),
            ("|one two one", "/one⏎", "one two |one"),
            ("|한글 단어", "w", "한글 |단어"),
            ("|a\n\nb", "}", "a\n|\nb"),
        ] {
            assert_eq!(run(before, keys), after, "{before:?} {keys}");
        }
    }

    #[test]
    fn edits() {
        for (before, keys, after) in [
            ("|foo bar", "dw", "|bar"),
            ("foo |bar\nx", "dw", "foo| \nx"),
            ("|a b c d", "2dw", "|c d"),
            ("|a b c d", "d2w", "|c d"),
            ("|foo bar", "cwx⎋", "|x bar"),
            ("foo(|a, b)", "ci(x⎋", "foo(|x)"),
            ("let a = \"f|oo\"", "ci\"바⎋", "let a = \"|바\""),
            ("foo b|ar baz", "daw", "foo |baz"),
            ("foo b|ar baz", "diw", "foo | baz"),
            ("<p>ol|d</p>", "citnew⎋", "<p>ne|w</p>"),
            ("a\n|b\nc", "dd", "a\n|c"),
            ("a\nb|", "dd", "|a"),
            ("|a\nb\nc", "2dd", "|c"),
            ("|a\nb\nc", "dj", "|c"),
            ("|a\nb\nc", "dG", "|"),
            ("a|bc", "D", "|a"),
            ("  a|bc", "ccx⎋", "  |x"),
            ("|abc", "x", "|bc"),
            ("|abc", "2x", "|c"),
            ("ab|c", "X", "a|c"),
            ("|abc", "rz", "|zbc"),
            ("|aBc", "3~", "Ab|C"),
            ("|a\n  b", "J", "a| b"),
            ("|a\nb", "yyjp", "a\nb\n|a"),
            ("a\n|b", "yyP", "a\n|b\nb"),
            ("|ab", "xp", "b|a"),
            ("|foo bar", "ywP", "foo| foo bar"),
            ("  |a", "ob⎋", "  a\n  |b"),
            ("  |a", "Ob⎋", "  |b\n  a"),
            ("|ab", "Ax⎋", "ab|x"),
            ("a|b", "Ix⎋", "|xab"),
            ("|a", "a한⎋", "a|한"),
            ("{\n  a|\n}", "ab⏎c⎋", "{\n  ab\n  |c\n}"),
            ("a, |b, c", "dt,", "a, |, c"),
            ("|a b", "dfb", "|"),
        ] {
            assert_eq!(run(before, keys), after, "{before:?} {keys}");
        }
    }

    #[test]
    fn undoes_and_repeats() {
        for (before, keys, after) in [
            ("|a b c", "dwdwu", "|b c"),
            ("|a b c", "dwdwuu®", "|b c"),
            ("|a", "axyz⎋u", "|a"),
            ("|a b c", "dw..", "|"),
            ("|a b c", "cwx⎋w.", "x |x c"),
            ("|a\nb\nc", "dd.", "|c"),
            ("|a b c d", "2dw.", "|"),
            ("|a", "u", "|a"),
        ] {
            assert_eq!(run(before, keys), after, "{before:?} {keys}");
        }
    }

    #[test]
    fn asks_to_save_or_close() {
        let ask = |keys: &str| {
            let mut line = editor();
            line.set("a\nb");
            type_keys(&mut Vim::default(), &mut line, keys)
        };
        assert_eq!((ask(":w⏎"), ask(":wq⏎"), ask("ZZ")), (Ask::Save, Ask::Save, Ask::Save));
        assert_eq!((ask(":q⏎"), ask(":q!⏎"), ask("ZQ")), (Ask::Close, Ask::Discard, Ask::Discard));
        assert_eq!((ask("⎋"), ask("d⎋"), ask("ix⎋")), (Ask::Close, Ask::Nothing, Ask::Nothing));
        assert_eq!((ask(":w⎋"), ask(":⌫")), (Ask::Nothing, Ask::Nothing));
        assert!(matches!(ask(":nope⏎"), Ask::Problem(_)) && matches!(ask("/zz⏎"), Ask::Problem(_)));
    }

    #[test]
    fn random_keys_never_break_the_text() {
        let keys: Vec<char> = "hjklwbe0$^Gg{}%dcyiaoOIAxXsSDCYJ~pPur.ftZ/:nN123\"(⎋⎋⏎⌫®한".chars().collect();
        let mut seed = 7u64;
        for _ in 0..300 {
            let mut line = editor();
            line.set("한글 (a \"b\") {\n\n  c😀\n}\n");
            let mut vim = Vim::default();
            for _ in 0..120 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let key = keys[(seed >> 33) as usize % keys.len()];
                type_keys(&mut vim, &mut line, &key.to_string());
                assert!(line.text().is_char_boundary(line.cursor()));
            }
        }
    }
}
