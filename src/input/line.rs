use std::ops::Range;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Debug, PartialEq)]
pub enum LineResult {
    Editing,
    Submit(String),
    Cancel,
}

#[derive(Default)]
pub struct LineEdit {
    text: String,
    cursor: usize,
    /// 줄 처음과 끝으로 가는 키가 전체가 아니라 커서가 있는 줄에서 움직인다.
    pub multiline: bool,
}

impl LineEdit {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// 커서의 바이트 위치. 항상 글자 경계다.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.into();
        self.cursor = text.len();
    }

    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    /// 붙여넣은 텍스트. 줄바꿈을 `\n`으로 맞추고 제어 문자를 뺀다.
    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let clean: String = text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    /// `burst`는 붙여넣기로 들어온 키인지다. 붙여넣은 Enter는 제출하지 않고 줄바꿈으로 넣는다.
    pub fn feed(&mut self, key: KeyEvent, burst: bool) -> LineResult {
        // AltGr로 치는 글자는 Ctrl+Alt로 들어온다.
        let ctrl =
            key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Enter if burst => self.insert("\n"),
            KeyCode::Enter => return LineResult::Submit(self.take()),
            KeyCode::Esc => return LineResult::Cancel,
            KeyCode::Tab if burst => self.insert("\t"),
            KeyCode::Char('w') if ctrl => {
                let word = self.before().trim_end();
                self.delete_back_to(
                    word.rfind(char::is_whitespace)
                        .map_or(0, |n| n + word[n..].chars().next().map_or(0, char::len_utf8)),
                );
            }
            KeyCode::Char('u') if ctrl => self.delete_back_to(self.line_start()),
            KeyCode::Char('a') if ctrl => self.cursor = self.line_start(),
            KeyCode::Char('e') if ctrl => self.cursor = self.line_end(),
            KeyCode::Char(_) if ctrl => {}
            KeyCode::Char(c) => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => self.delete_back_to(self.previous()),
            KeyCode::Delete => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => {
                self.cursor += self.text[self.cursor..].chars().next().map_or(0, char::len_utf8);
            }
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            _ => {}
        }
        LineResult::Editing
    }

    /// `start`부터 커서까지를 `text`로 바꾼다.
    pub fn complete(&mut self, start: usize, text: &str) {
        self.replace(start..self.cursor, text);
    }

    pub(super) fn replace(&mut self, range: Range<usize>, text: &str) {
        self.text.replace_range(range.clone(), text);
        self.cursor = range.start + text.len();
    }

    pub fn move_to(&mut self, at: usize) {
        self.cursor = self.text.floor_char_boundary(at);
    }

    fn line_start(&self) -> usize {
        self.before().rfind('\n').filter(|_| self.multiline).map_or(0, |n| n + 1)
    }

    fn line_end(&self) -> usize {
        let end = self.text[self.cursor..].find('\n').filter(|_| self.multiline);
        end.map_or(self.text.len(), |n| self.cursor + n)
    }

    pub fn rows(&self, width: usize) -> Vec<Range<usize>> {
        split_rows(&self.text, width)
    }

    /// 커서의 줄과 열.
    pub fn place(&self, rows: &[Range<usize>]) -> (usize, usize) {
        let row = rows.partition_point(|r| r.start <= self.cursor).saturating_sub(1);
        (row, self.text[rows[row].start..self.cursor].chars().map(shown_width).sum())
    }

    /// 열을 지키면서 화면의 줄 단위로 옮긴다.
    pub fn move_rows(&mut self, delta: isize, width: usize) {
        let rows = self.rows(width);
        let (row, column) = self.place(&rows);
        let to = row.saturating_add_signed(delta).min(rows.len() - 1);
        let mut used = 0;
        let passed = |(_, c): &(usize, char)| {
            used += shown_width(*c);
            used <= column
        };
        let line = &self.text[rows[to].clone()];
        let skipped: usize = line.char_indices().take_while(passed).map(|(_, c)| c.len_utf8()).sum();
        self.cursor = rows[to].start + skipped;
        // 접힌 줄의 끝은 다음 줄의 처음과 같은 자리다.
        if to != row && rows.get(to + 1).is_some_and(|next| next.start == self.cursor) {
            self.cursor = self.previous();
        }
    }

    fn before(&self) -> &str {
        &self.text[..self.cursor]
    }

    fn previous(&self) -> usize {
        self.before().char_indices().next_back().map_or(0, |(n, _)| n)
    }

    fn delete_back_to(&mut self, start: usize) {
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }
}

/// 화면 폭에 맞춰 나눈 줄.
pub fn split_rows(text: &str, width: usize) -> Vec<Range<usize>> {
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0);
    for (n, c) in text.char_indices() {
        if c == '\n' {
            rows.push(start..n);
            (start, used) = (n + 1, 0);
            continue;
        }
        if used + shown_width(c) > width && n > start {
            rows.push(start..n);
            (start, used) = (n, 0);
        }
        used += shown_width(c);
    }
    rows.push(start..text.len());
    rows
}

/// `text::clean`이 보여 주는 폭.
fn shown_width(c: char) -> usize {
    if c == '\t' { 2 } else { c.width().unwrap_or(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> LineEdit {
        let mut line = LineEdit::default();
        line.insert(text);
        line
    }

    fn press(line: &mut LineEdit, code: KeyCode) -> LineResult {
        line.feed(KeyEvent::from(code), false)
    }

    fn ctrl(line: &mut LineEdit, c: char) {
        line.feed(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL), false);
    }

    #[test]
    fn edits_korean() {
        let mut l = line("가나다");
        press(&mut l, KeyCode::Left);
        press(&mut l, KeyCode::Backspace);
        assert_eq!((l.text(), l.cursor()), ("가다", 3));
        press(&mut l, KeyCode::Home);
        press(&mut l, KeyCode::Backspace);
        press(&mut l, KeyCode::Left);
        press(&mut l, KeyCode::Delete);
        press(&mut l, KeyCode::Char('a'));
        press(&mut l, KeyCode::End);
        press(&mut l, KeyCode::Right);
        press(&mut l, KeyCode::Delete);
        press(&mut l, KeyCode::Char('b'));
        assert_eq!((l.text(), l.cursor()), ("a다b", 5));
    }

    #[test]
    fn deletes_words_and_lines() {
        let mut l = line("하나 둘  셋");
        ctrl(&mut l, 'w');
        assert_eq!(l.text(), "하나 둘  ");
        ctrl(&mut l, 'w');
        assert_eq!(l.text(), "하나 ");
        l.insert("x y");
        press(&mut l, KeyCode::Left);
        ctrl(&mut l, 'u');
        assert_eq!((l.text(), l.cursor()), ("y", 0));
        ctrl(&mut l, 'x');
        assert_eq!(l.text(), "y");
    }

    #[test]
    fn altgr_types_text() {
        let mut l = line("");
        l.feed(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT), false);
        assert_eq!(l.text(), "@");
    }

    #[test]
    fn only_a_deliberate_enter_submits() {
        let mut l = line("ab");
        press(&mut l, KeyCode::Left);
        assert_eq!(l.feed(KeyEvent::from(KeyCode::Enter), true), LineResult::Editing);
        assert_eq!(l.text(), "a\nb");
        assert_eq!(press(&mut l, KeyCode::Enter), LineResult::Submit("a\nb".into()));
        assert_eq!((l.text(), l.cursor()), ("", 0));
    }

    #[test]
    fn cancel_keeps_text() {
        let mut l = line("ab");
        assert_eq!(press(&mut l, KeyCode::Esc), LineResult::Cancel);
        assert_eq!(l.take(), "ab");
    }

    #[test]
    fn insert_cleans_pasted_text() {
        assert_eq!(line("a\r\nb\rc\td\x1b[0m\0").text(), "a\nb\nc\td[0m");
    }

    #[test]
    fn moves_over_wrapped_rows() {
        let mut l = line("가나다라\n\na\tb");
        l.multiline = true;
        let rows = l.rows(5);
        assert_eq!(rows, [0..6, 6..12, 13..13, 14..17]);
        assert_eq!(l.place(&rows), (3, 4));
        l.move_rows(-1, 5);
        assert_eq!(l.place(&rows), (2, 0));
        l.move_rows(-9, 5);
        assert_eq!(l.cursor(), 0);
        l.move_rows(9, 5);
        press(&mut l, KeyCode::End);
        assert_eq!(l.cursor(), 17);
        press(&mut l, KeyCode::Home);
        assert_eq!(l.cursor(), 14);
        l.set("abcde12");
        l.move_rows(-1, 5);
        assert_eq!(l.cursor(), 2);
        l.set("abcdefgh\nabcdef");
        l.cursor = 5;
        press(&mut l, KeyCode::End);
        assert_eq!(l.cursor(), 8);
        ctrl(&mut l, 'u');
        assert_eq!(l.text(), "\nabcdef");
    }

    #[test]
    fn set_replaces_text() {
        let mut l = line("abc");
        l.set("가");
        assert_eq!((l.text(), l.cursor()), ("가", 3));
    }
}
