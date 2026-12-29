//! 페이지 고치기. 스타일 선언, 노드의 HTML, 스토리지 값.

use std::ops::Range;
use std::sync::Arc;

use super::styles::{Block, StyleKind, StyleLine, nudge};
use super::*;

/// 이보다 큰 HTML은 한 줄씩 고치기에 너무 크고, 키를 누를 때마다 느려진다.
const MAX_HTML: usize = 256 << 10;

/// 브라우저가 되돌릴 수 있는 수정.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// `range`에 있는 `{}` 안의 내용을 `text`로 바꾼다.
    Style {
        sheet: String,
        range: Value,
        text: String,
    },
    Html {
        node: NodeId,
        html: String,
    },
    Remove(NodeId),
    Undo,
    Redo,
}

/// 입력 줄이나 편집기에서 고치고 있는 대상.
pub(super) enum Editing {
    /// `span`이 없으면 새 선언을 넣는다.
    Declaration {
        block: Arc<Block>,
        span: Option<Range<usize>>,
    },
    Html(NodeId),
    Storage {
        origin: String,
        item: StorageItem,
    },
}

pub(super) struct Session {
    what: Editing,
    original: String,
    /// 편집기에서 맨 위에 보이는 줄.
    top: usize,
    /// 고친 내용을 버릴지 한 번 물었다.
    leaving: bool,
}

/// 스타일의 위치를 믿을 수 있는지. 고친 뒤 새 위치를 받기 전에 또 고치면 옛 위치에 쓰게 된다.
#[derive(Default)]
pub(super) struct Positions {
    in_flight: usize,
    stale: bool,
}

impl Positions {
    fn ready(&self) -> bool {
        self.in_flight == 0 && !self.stale
    }
}

/// 사라진 노드의 자리.
pub(super) struct Place {
    node: NodeId,
    parent: NodeId,
    index: usize,
    open: bool,
}

/// 화면에 그릴 편집기의 줄, 맨 위에 보일 줄, 커서의 줄과 열.
pub struct Editor<'a> {
    pub rows: Vec<&'a str>,
    pub top: usize,
    pub cursor: (usize, usize),
}

impl App {
    fn begin_edit(&mut self, what: Editing, text: &str) {
        self.mode = Mode::Edit;
        self.prompt.multiline = !matches!(what, Editing::Declaration { .. });
        self.prompt.set(text);
        if self.prompt.multiline {
            self.prompt.move_to_start();
        }
        self.editing = Some(Session { what, original: text.into(), top: 0, leaving: false });
    }

    /// 여러 줄 편집기가 열려 있는지.
    pub fn in_editor(&self) -> bool {
        self.mode == Mode::Edit && self.prompt.multiline
    }

    /// 커서가 줄 끝에 설 수 있게 한 칸을 남긴다.
    fn editor_width(&self) -> usize {
        usize::from(self.size.0).saturating_sub(1).max(2)
    }

    pub fn editor(&self) -> Option<Editor<'_>> {
        let session = self.editing.as_ref().filter(|_| self.in_editor())?;
        let ranges = self.prompt.rows(self.editor_width());
        let cursor = self.prompt.place(&ranges);
        let top = session.top.clamp((cursor.0 + 1).saturating_sub(self.page()), cursor.0);
        let rows = ranges.into_iter().map(|r| &self.prompt.text()[r]).collect();
        Some(Editor { rows, top, cursor })
    }

    pub(super) fn keep_editor_top(&mut self) {
        let top = self.editor().map(|e| e.top);
        if let (Some(session), Some(top)) = (&mut self.editing, top) {
            session.top = top;
        }
    }

    /// 편집기의 키. Enter는 줄을 나누고 Ctrl-s로 적용한다.
    pub(super) fn edit_text(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        let ctrl = |c: char| {
            let pressed = matches!(key.code, KeyCode::Char(k) if from_hangul(k, false) == c);
            pressed && key.modifiers == KeyModifiers::CONTROL
        };
        let (width, page) = (self.editor_width(), self.page() as isize);
        let Some(session) = &mut self.editing else { return vec![] };
        let asked = std::mem::take(&mut session.leaving);
        match key.code {
            KeyCode::Esc => {
                if asked || self.prompt.text() == session.original {
                    self.leave_prompt();
                } else {
                    session.leaving = true;
                    self.error("고친 내용을 버리려면 Esc를 한 번 더 누르세요");
                }
            }
            _ if ctrl('c') => return self.edit_text(KeyEvent::from(KeyCode::Esc), burst),
            _ if ctrl('s') => return self.submit_editor(),
            KeyCode::Enter => self.prompt.insert("\n"),
            KeyCode::Tab if !burst => self.prompt.insert("  "),
            KeyCode::Up => self.prompt.move_rows(-1, width),
            KeyCode::Down => self.prompt.move_rows(1, width),
            KeyCode::PageUp => self.prompt.move_rows(-page, width),
            KeyCode::PageDown => self.prompt.move_rows(page, width),
            _ => {
                self.prompt.feed(key, burst);
            }
        }
        vec![]
    }

    fn submit_editor(&mut self) -> Vec<Effect> {
        let Some(session) = self.editing.take() else { return vec![] };
        let text = self.prompt.take();
        self.leave_prompt();
        if text == session.original {
            self.notice("바뀐 내용이 없습니다");
            return vec![];
        }
        match session.what {
            Editing::Html(node) => {
                self.remember_place(node);
                vec![Effect::Edit(Edit::Html { node, html: text })]
            }
            Editing::Storage { origin, item } => {
                self.notice(format!("고쳤습니다: {}", item.key));
                vec![Effect::SetStorage { origin, item: StorageItem { value: text, ..item } }]
            }
            Editing::Declaration { .. } => vec![],
        }
    }

    // --- HTML과 스토리지 ---

    pub(super) fn edit_item(&mut self) -> Vec<Effect> {
        match self.view {
            View::Elements => match self.dom.rows().get(self.cursor()).map(|r| r.node) {
                Some(node) => vec![Effect::LoadHtml(node)],
                None => vec![],
            },
            View::Application => {
                let item = match self.storage.get(self.cursor()) {
                    Some(StorageRow::Item(item)) => item.clone(),
                    _ => {
                        self.error("고칠 항목을 고르세요");
                        return vec![];
                    }
                };
                if item.area == Area::Cookies {
                    self.error("쿠키는 고칠 수 없습니다. i를 눌러 document.cookie로 바꾸세요");
                } else if let Some(target) = &self.target {
                    let (origin, value) = (origin(&target.url).into(), item.value.clone());
                    self.begin_edit(Editing::Storage { origin, item }, &value);
                }
                vec![]
            }
            _ => self.wrong_view("e", "Elements와 Application"),
        }
    }

    pub(super) fn open_html(&mut self, node: NodeId, html: String) {
        // 기다리는 동안 다른 일을 시작했으면 방해하지 않는다.
        let waiting = self.mode == Mode::Normal && self.popup.is_none() && self.view == View::Elements;
        if !waiting || self.dom.rows().get(self.cursor()).is_none_or(|r| r.node != node) {
            return;
        }
        if html.len() > MAX_HTML {
            let size = human_size(html.len() as u64);
            return self.error(format!("{size}라서 한 번에 고치기에는 너무 큽니다. 안쪽 요소를 고르세요"));
        }
        self.begin_edit(Editing::Html(node), &html);
    }

    pub(super) fn remove_node(&mut self) -> Vec<Effect> {
        let Some(node) = self.dom.rows().get(self.cursor()).map(|r| r.node) else { return vec![] };
        self.remember_place(node);
        vec![Effect::Edit(Edit::Remove(node))]
    }

    fn remember_place(&mut self, node: NodeId) {
        let open = self.selected_fold().is_some_and(|(_, fold)| fold == Fold::Open);
        let place = self.dom.place(node);
        self.replaced = place.map(|(parent, index)| Place { node, parent, index, open });
    }

    pub(super) fn history(&mut self, edit: Edit) -> Vec<Effect> {
        let undo = edit == Edit::Undo;
        let (from, to) = match undo {
            true => (&mut self.undoable, &mut self.redoable),
            false => (&mut self.redoable, &mut self.undoable),
        };
        if *from == 0 {
            self.error(if undo {
                "되돌릴 수정이 없습니다"
            } else {
                "다시 할 수정이 없습니다"
            });
            return vec![];
        }
        *from -= 1;
        *to += 1;
        self.positions.in_flight += 1;
        vec![Effect::Edit(edit)]
    }

    pub(super) fn on_edited(&mut self, edit: Edit, result: Result<(), String>) -> Vec<Effect> {
        let style = matches!(edit, Edit::Style { .. } | Edit::Undo | Edit::Redo);
        self.styled = None;
        if style {
            self.positions.in_flight = self.positions.in_flight.saturating_sub(1);
            self.positions.stale = true;
        }
        if let Err(error) = result {
            // 입력한 HTML을 잃지 않게 다시 연다.
            if let Edit::Html { node, html } = edit
                && self.mode == Mode::Normal
                && self.popup.is_none()
            {
                self.begin_edit(Editing::Html(node), &html);
                self.editing.as_mut().unwrap().original.clear();
            }
            self.error(format!("고치지 못했습니다: {error}"));
            return vec![];
        }
        if !matches!(edit, Edit::Undo | Edit::Redo) {
            self.undoable += 1;
            self.redoable = 0;
        }
        self.notice(match edit {
            Edit::Undo => "되돌렸습니다. Ctrl-r로 다시 하기",
            Edit::Redo => "다시 했습니다. u로 되돌리기",
            Edit::Remove(_) => "지웠습니다. u로 되돌리기",
            _ => "고쳤습니다. u로 되돌리기",
        });
        let Some(place) = self.replaced.take().filter(|p| !self.dom.contains(p.node)) else { return vec![] };
        if let Some(node) = self.dom.child_near(place.parent, place.index) {
            self.dom.selected = node;
            if place.open && matches!(edit, Edit::Html { .. }) && self.dom.expand(node) {
                return vec![Effect::RequestChildren(node)];
            }
        }
        vec![]
    }

    // --- 스타일 ---

    pub(super) fn open_styles(&mut self) -> Vec<Effect> {
        if self.view != View::Elements {
            return self.wrong_view("s", "Elements");
        }
        let Some(node) = self.dom.element_for(self.dom.selected) else { return vec![] };
        if self.styled != Some(node) || self.styles_pending {
            self.styles_all.clear();
            self.styled = None;
        }
        let cursor = first_editable(&self.styles_all);
        self.popup = Some(Popup::Styles { cursor, top: 0, search: None });
        vec![]
    }

    pub(super) fn set_styles(&mut self, node: NodeId, brief: Vec<StyleLine>, all: Vec<StyleLine>) {
        let first = self.styles_all.is_empty();
        self.styles = brief;
        self.styles_all = all;
        let same = self.styles_of.replace(node) == Some(node);
        let last = self.styles.len().saturating_sub(self.page());
        self.styles_scroll = if same { self.styles_scroll.min(last) } else { 0 };
        let last = self.styles_all.len().saturating_sub(1);
        if let Some(Popup::Styles { cursor, .. }) = &mut self.popup {
            *cursor = if first { first_editable(&self.styles_all) } else { (*cursor).min(last) };
        }
        // `styled`가 비었으면 더 새로운 내용을 받아야 한다.
        if self.positions.in_flight == 0 && self.styled.is_some() {
            self.positions.stale = false;
        }
    }

    /// 스타일 화면에서 맨 위에 보일 줄.
    pub fn styles_top(&self) -> usize {
        let Some(Popup::Styles { cursor, top, .. }) = self.popup else { return self.styles_scroll };
        top.clamp((cursor + 1).saturating_sub(self.page()), cursor)
    }

    pub(super) fn move_in_styles(&mut self, delta: isize) {
        let last = self.styles_all.len().saturating_sub(1);
        if let Some(Popup::Styles { cursor, .. }) = &mut self.popup {
            *cursor = cursor.saturating_add_signed(delta).min(last);
        }
        self.keep_styles_top();
    }

    pub(super) fn keep_styles_top(&mut self) {
        let now = self.styles_top();
        if let Some(Popup::Styles { top, .. }) = &mut self.popup {
            *top = now;
        }
    }

    pub(super) fn styles_text(&self) -> String {
        let lines: Vec<_> = self.styles_all.iter().map(|l| l.text.as_str()).collect();
        lines.join("\n")
    }

    /// 복사할 내용. 선언이면 그 선언, 선택자면 규칙 전체.
    pub(super) fn style_text(&self, cursor: usize) -> Option<String> {
        let line = self.styles_all.get(cursor)?;
        if line.kind != StyleKind::Selector || line.text == "}" {
            return Some(line.text.trim().into());
        }
        let rest = &self.styles_all[cursor..];
        let end = rest.iter().position(|l| l.text == "}")?;
        Some(rest[..=end].iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n"))
    }

    /// 스타일 화면에서만 뜻이 있는 키. 나머지는 `None`.
    pub(super) fn act_in_styles(&mut self, action: Action, cursor: usize) -> Option<Vec<Effect>> {
        let changes = matches!(
            action,
            Action::Open
                | Action::Edit
                | Action::Add
                | Action::Toggle
                | Action::Delete
                | Action::Increase
                | Action::Decrease
        );
        match action {
            Action::Undo => return Some(self.history(Edit::Undo)),
            Action::Redo => return Some(self.history(Edit::Redo)),
            Action::Whole => {
                self.show_output(self.styles_text());
                return Some(vec![]);
            }
            Action::Styles => {
                self.popup = None;
                return Some(vec![]);
            }
            _ if !changes => return None,
            _ if !self.positions.ready() => return Some(vec![]),
            _ => {}
        }
        let line = self.styles_all.get(cursor)?;
        let Some(block) = line.block.clone() else {
            self.error("페이지에 적힌 스타일만 고칠 수 있습니다. 위쪽 element.style에서 a로 덮어쓰세요");
            return Some(vec![]);
        };
        let Some(span) = line.span.clone() else {
            match action {
                Action::Open | Action::Edit | Action::Add => {
                    self.begin_edit(Editing::Declaration { block, span: None }, "");
                }
                _ => self.error("속성을 고르세요"),
            }
            return Some(vec![]);
        };
        let (declaration, disabled) = block.declaration(&span);
        let text = match action {
            Action::Add => {
                self.begin_edit(Editing::Declaration { block, span: None }, "");
                return Some(vec![]);
            }
            Action::Toggle if disabled => format!("{declaration};"),
            Action::Toggle if declaration.contains("*/") => {
                self.error("주석이 들어 있어서 끌 수 없습니다");
                return Some(vec![]);
            }
            Action::Toggle => format!("/* {declaration}; */"),
            Action::Delete => String::new(),
            Action::Increase | Action::Decrease => {
                let up = action == Action::Increase;
                match nudge(&declaration, up) {
                    Some(text) => format!("{text};"),
                    None => {
                        self.error("이 값에는 숫자가 없습니다");
                        return Some(vec![]);
                    }
                }
            }
            _ => {
                self.begin_edit(Editing::Declaration { block, span: Some(span) }, &declaration);
                return Some(vec![]);
            }
        };
        Some(self.write_block(&block, block.replace(span, &text)))
    }

    pub(super) fn submit_declaration(&mut self, text: &str) -> Vec<Effect> {
        let Some(Session { what, original, .. }) = self.editing.take() else { return vec![] };
        let Editing::Declaration { block, span } = what else { return vec![] };
        let declaration = text.trim().trim_end_matches([';', ' ']).replace('\n', " ");
        let changed = match (span.clone(), declaration.is_empty()) {
            (None, true) => return vec![],
            (Some(span), true) => block.replace(span, ""),
            _ if declaration == original => return vec![],
            _ if !declaration.contains(':') => {
                self.begin_edit(Editing::Declaration { block, span }, text);
                self.editing.as_mut().unwrap().original = original;
                self.error("이름: 값 형태로 입력하세요. 예: color: red");
                return vec![];
            }
            (Some(span), false) => block.replace(span, &format!("{declaration};")),
            (None, false) => block.append(&format!("{declaration};")),
        };
        self.write_block(&block, changed)
    }

    fn write_block(&mut self, block: &Block, text: String) -> Vec<Effect> {
        self.positions.in_flight += 1;
        vec![Effect::Edit(Edit::Style { sheet: block.sheet.clone(), range: block.range.clone(), text })]
    }
}

fn first_editable(lines: &[StyleLine]) -> usize {
    lines.iter().position(|l| l.block.is_some()).unwrap_or(0)
}
