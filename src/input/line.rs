use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
            KeyCode::Char('u') if ctrl => self.delete_back_to(0),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.text.len(),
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
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            _ => {}
        }
        LineResult::Editing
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
    fn set_replaces_text() {
        let mut l = line("abc");
        l.set("가");
        assert_eq!((l.text(), l.cursor()), ("가", 3));
    }
}
