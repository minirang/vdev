//! 소스 코드 화면. 줄 번호와 커서가 있고, 중단점을 걸 수 있다.

use std::ops::Range;

use super::popup::next_hit;
use super::{ExportItem, SearchState};
use crate::input::line::split_rows;

/// 화면의 한 줄. 긴 줄은 여러 줄로 나뉜다.
#[derive(Debug, PartialEq)]
pub struct CodeRow {
    pub line: usize,
    /// 이 줄이 시작하는 열. CDP처럼 UTF-16으로 센다.
    pub column: usize,
    pub range: Range<usize>,
}

pub struct Code {
    /// 내용을 다시 받을 때 쓴다.
    pub item: ExportItem,
    pub url: String,
    /// 중단점을 걸 수 있는 파일인지.
    pub script: bool,
    pub text: String,
    pub rows: Vec<CodeRow>,
    pub cursor: usize,
    pub top: usize,
    pub search: Option<SearchState>,
    width: usize,
}

impl Code {
    pub fn new(item: ExportItem, url: String, script: bool, text: String, width: usize) -> Code {
        let mut code =
            Code { item, url, script, text, rows: vec![], cursor: 0, top: 0, search: None, width: 0 };
        code.layout(width);
        code
    }

    pub fn digits(&self) -> usize {
        let lines = self.rows.last().map_or(1, |r| r.line + 1);
        (lines.ilog10() as usize + 1).max(3)
    }

    /// 커서가 있는 자리를 지키면서 폭에 맞춰 다시 나눈다. `width`는 줄 번호까지 더한 폭.
    pub fn layout(&mut self, width: usize) {
        if self.width == width {
            return;
        }
        let at = self.rows.get(self.cursor).map(|r| (r.line, r.column));
        let above = self.cursor - self.top.min(self.cursor);
        self.width = width;
        let digits = (self.text.matches('\n').count() + 1).ilog10() as usize + 1;
        let ranges = split_rows(&self.text, width.saturating_sub(digits.max(3) + 3).max(8));
        let (mut line, mut column, mut end) = (0, 0, 0);
        self.rows.clear();
        for range in ranges {
            if range.start > end {
                (line, column) = (line + 1, 0);
            }
            let length = self.text[range.clone()].encode_utf16().count();
            end = range.end;
            self.rows.push(CodeRow { line, column, range });
            column += length;
        }
        if let Some((line, column)) = at {
            self.cursor = self.row_at(line, column);
            self.top = self.cursor - above.min(self.cursor);
        }
    }

    pub fn set_text(&mut self, text: String) {
        let width = std::mem::take(&mut self.width);
        self.text = text;
        self.layout(width);
    }

    pub fn row_at(&self, line: usize, column: usize) -> usize {
        self.rows.partition_point(|r| (r.line, r.column) <= (line, column)).saturating_sub(1)
    }

    pub fn place(&self) -> (usize, usize) {
        self.rows.get(self.cursor).map_or((0, 0), |r| (r.line, r.column))
    }

    /// `row`에 `line`과 `column`이 들어 있는지.
    pub fn holds(&self, row: usize, line: usize, column: usize) -> bool {
        self.rows[row].line == line && self.row_at(line, column) == row
    }

    pub fn go(&mut self, line: usize, column: usize, page: usize) {
        self.cursor = self.row_at(line, column);
        if !(self.top..self.top + page).contains(&self.cursor) {
            self.top = self.cursor.saturating_sub(page / 3);
        }
    }

    pub fn step(&mut self, delta: isize, page: usize) {
        self.cursor = self.cursor.saturating_add_signed(delta).min(self.rows.len() - 1);
        self.keep_top(page);
    }

    pub fn keep_top(&mut self, page: usize) {
        self.top = self.top.clamp((self.cursor + 1).saturating_sub(page), self.cursor);
    }

    pub fn find(&mut self, query: &str, forward: bool, page: usize) -> bool {
        let wanted = query.to_lowercase();
        let holds = |n: &usize| {
            let row = &self.rows[*n];
            let text = &self.text[row.range.clone()];
            // 접힌 자리에 걸친 글자도 찾는다.
            let rest = &self.text[row.range.end..];
            let more = rest.char_indices().take(query.len() + 1).take_while(|(_, c)| *c != '\n');
            let more = more.last().map_or(0, |(n, c)| n + c.len_utf8());
            let (text, more) = (text.to_lowercase(), rest[..more].to_lowercase());
            let length = text.len();
            (text + &more).find(&wanted).is_some_and(|at| at < length)
        };
        let hits: Vec<usize> = (0..self.rows.len()).filter(holds).collect();
        let found = next_hit(&hits, Some(self.cursor), forward);
        self.search = found.map(|n| SearchState { query: query.into(), total: hits.len(), current: n + 1 });
        if let Some(n) = found {
            let (line, column) = (self.rows[hits[n]].line, self.rows[hits[n]].column);
            self.go(line, column, page);
        }
        found.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(text: &str, width: usize) -> Code {
        Code::new(ExportItem::Text(String::new()), "http://a/a.js".into(), true, text.into(), width)
    }

    fn places(code: &Code) -> Vec<(usize, usize)> {
        code.rows.iter().map(|r| (r.line, r.column)).collect()
    }

    #[test]
    fn folds_long_lines_and_keeps_the_place() {
        let mut code = code("a\n\n0123456789abcdef\n끝😀", 6 + 10);
        assert_eq!(places(&code), [(0, 0), (1, 0), (2, 0), (2, 10), (3, 0)]);
        assert_eq!((code.row_at(2, 12), code.row_at(3, 9), code.row_at(99, 0)), (3, 4, 4));
        assert!(code.holds(3, 2, 15) && !code.holds(2, 2, 15));
        code.cursor = 3;
        code.layout(6 + 8);
        assert_eq!((places(&code)[3], code.cursor), ((2, 8), 3));
        code.set_text("x".into());
        assert_eq!((code.cursor, code.rows.len()), (0, 1));
    }

    #[test]
    fn finds_text_across_folds() {
        let mut code = code("one\n01234567NEEDLE\nneedle", 6 + 10);
        assert!(code.find("needle", true, 5));
        assert_eq!((code.cursor, code.search.as_ref().unwrap().total), (1, 2));
        assert!(code.find("needle", true, 5) && code.cursor == 3);
        assert!(!code.find("없음", true, 5) && code.search.is_none());
    }
}
