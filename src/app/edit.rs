//! 페이지 고치기. 스타일 선언, 노드의 HTML, 스토리지 값, 파일.

use std::ops::Range;
use std::sync::Arc;

use super::debug::Breakpoint;
use super::intercept::Held;
use super::styles::{Block, StyleKind, StyleLine, nudge};
use super::*;
use crate::cdp::tab::{FrameNo, frame_of_node, split_tag};
use crate::input::vim::{Ask, Vim};

/// 이보다 큰 내용은 한 줄씩 고치기에 너무 크고, 키를 누를 때마다 느려진다.
const MAX_TEXT: usize = 256 << 10;

const NODE_GONE: &str = "페이지가 새로고침되어 고치던 요소가 없습니다. :q!로 닫고 다시 고르세요";

/// 브라우저가 되돌릴 수 있는 수정.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// `range`에 있는 `{}` 안의 내용을 `text`로 바꾼다.
    Style {
        sheet: String,
        range: Value,
        text: String,
    },
    /// `range`에 있는 선택자를 바꾼다.
    Selector {
        sheet: String,
        range: Value,
        selector: String,
    },
    /// 빈 규칙을 새로 넣는다.
    Rule {
        frame: String,
        selector: String,
    },
    Html {
        node: NodeId,
        html: String,
    },
    Remove(NodeId),
    /// 스타일시트 전체를 바꾼다.
    Sheet {
        sheet: String,
        text: String,
    },
    /// 되돌리기 기록은 iframe마다 따로 있다.
    Undo(FrameNo),
    Redo(FrameNo),
}

impl Edit {
    pub fn session(&self) -> FrameNo {
        match self {
            Edit::Style { sheet, .. } | Edit::Selector { sheet, .. } | Edit::Sheet { sheet, .. } => {
                split_tag(sheet).0
            }
            Edit::Rule { frame, .. } => split_tag(frame).0,
            Edit::Html { node, .. } | Edit::Remove(node) => frame_of_node(*node),
            Edit::Undo(session) | Edit::Redo(session) => *session,
        }
    }
}

/// 입력 줄이나 편집기에서 고치고 있는 대상.
pub(super) enum Editing {
    /// `span`이 없으면 새 선언을 넣는다.
    Declaration {
        block: Arc<Block>,
        span: Option<Range<usize>>,
    },
    Selector {
        sheet: String,
        range: Value,
    },
    Rule,
    /// 새로고침으로 노드가 사라졌으면 `None`.
    Html(Option<NodeId>),
    Storage {
        origin: String,
        item: StorageItem,
    },
    Cookie {
        page: String,
        old: Value,
    },
    /// 새 스토리지 항목이나 쿠키.
    Item {
        page: String,
        area: Area,
    },
    /// 중단점의 조건.
    Condition(Breakpoint),
    /// 멈춘 요청.
    Request(Box<Held>),
    /// 주소가 `pattern`인 요청에 줄 응답.
    Answer {
        pattern: String,
        file: bool,
    },
    /// 가로채기 규칙. 번호가 없으면 새 규칙.
    Pattern(Option<usize>),
    File {
        resource: Resource,
        sheet: Option<String>,
    },
}

impl Editing {
    /// 여러 줄 편집기에서 고치는 것인지.
    fn is_long(&self) -> bool {
        matches!(
            self,
            Editing::Html(_)
                | Editing::Storage { .. }
                | Editing::Cookie { .. }
                | Editing::Request(_)
                | Editing::Answer { .. }
                | Editing::File { .. }
        )
    }
}

pub(super) struct Session {
    what: Editing,
    original: String,
    /// 편집기에서 맨 위에 보이는 줄.
    top: usize,
    vim: Vim,
}

/// 스타일의 위치를 믿을 수 있는지. 고친 뒤 새 위치를 받기 전에 또 고치면 옛 위치에 쓰게 된다.
#[derive(Default)]
pub(super) struct Positions {
    pub(super) in_flight: usize,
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
    pub(super) fn begin_edit(&mut self, what: Editing, text: &str) {
        self.mode = Mode::Edit;
        self.prompt.multiline = what.is_long();
        self.prompt.set(text);
        if self.prompt.multiline {
            self.prompt.move_to(0);
        }
        self.editing = Some(Session { what, original: text.into(), top: 0, vim: Vim::default() });
    }

    /// 적용하지 못한 내용을 잃지 않게 다시 연다.
    pub(super) fn reopen_editor(&mut self, what: Editing, text: &str, error: String) {
        self.begin_edit(what, text);
        if let Some(session) = &mut self.editing {
            session.original.clear();
        }
        self.error(error);
    }

    /// 한 줄씩 고치기에 너무 크면 알리고 `false`.
    pub(super) fn fits_editor(&mut self, text: &str) -> bool {
        let fits = text.len() <= MAX_TEXT;
        if !fits {
            let size = human_size(text.len() as u64);
            self.error(format!("{size}라서 여기서 고치기에는 너무 큽니다. :w 파일로 저장할 수는 있습니다"));
        }
        fits
    }

    /// 입력 줄 앞에 보일 이름.
    pub fn edit_name(&self) -> &'static str {
        match self.editing.as_ref().map(|s| &s.what) {
            Some(Editing::Selector { .. }) => " SELECTOR ",
            Some(Editing::Rule) => " NEW RULE ",
            Some(Editing::Item { .. }) => " 이름=값 ",
            Some(Editing::Condition(_)) => " 조건 ",
            Some(Editing::Pattern(_)) => " RULE ",
            _ => " STYLE ",
        }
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

    pub(super) fn lose_edited_node(&mut self) {
        if let Some(Session { what: Editing::Html(node), .. }) = &mut self.editing {
            *node = None;
            self.error(NODE_GONE);
        }
    }

    /// iframe이 새로고침되면 같은 번호가 다른 노드를 가리킬 수 있다.
    pub(super) fn lose_edited_node_in(&mut self, session: FrameNo) {
        let inside = |s: &Session| matches!(s.what, Editing::Html(Some(n)) if frame_of_node(n) == session);
        if self.editing.as_ref().is_some_and(inside) {
            self.lose_edited_node();
        }
    }

    pub(super) fn keep_editor_top(&mut self) {
        let top = self.editor().map(|e| e.top);
        if let (Some(session), Some(top)) = (&mut self.editing, top) {
            session.top = top;
        }
    }

    /// 편집기의 Vim 상태.
    pub fn vim(&self) -> Option<&Vim> {
        self.editing.as_ref().filter(|_| self.in_editor()).map(|s| &s.vim)
    }

    pub(super) fn paste_in_editor(&mut self, text: &str) {
        if let Some(session) = &mut self.editing {
            session.vim.paste(&mut self.prompt, text);
        }
    }

    /// 편집기의 키. 노멀 모드에서 시작하고 `:w`나 Ctrl-s로 적용한다.
    pub(super) fn edit_text(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        // 컴퓨터가 바쁘면 직접 친 키도 몰려 온다. 글자를 쓰는 중이 아니면 명령으로 읽고, 적용하거나 닫지만 않는다.
        let writing = self.vim().is_some_and(|v| v.inserting || v.command.is_some());
        if burst && writing {
            match key.code {
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.paste_in_editor(&c.to_string());
                    return vec![];
                }
                KeyCode::Enter if self.vim().is_some_and(|v| v.command.is_some()) => {
                    self.warn_about_paste();
                    return vec![];
                }
                KeyCode::Enter => {
                    self.paste_in_editor("\n");
                    return vec![];
                }
                KeyCode::Tab => {
                    self.paste_in_editor("\t");
                    return vec![];
                }
                _ => {}
            }
        }
        if matches!(key.code, KeyCode::Char(c) if from_hangul(c, false) == 's')
            && key.modifiers == KeyModifiers::CONTROL
        {
            return self.submit_editor();
        }
        let (width, page) = (self.editor_width(), self.page());
        let Some(session) = &mut self.editing else { return vec![] };
        match session.vim.feed(&mut self.prompt, key, width, page) {
            Ask::Nothing => {}
            Ask::Close if self.prompt.text() != session.original => {
                self.error("고친 내용이 있습니다. :w로 적용하거나 :q!로 버리세요");
            }
            Ask::Save | Ask::Close | Ask::Discard if burst => {
                self.notice("키가 한꺼번에 들어와서 닫지 않았습니다. 한 번 더 입력하세요");
            }
            Ask::Save => return self.submit_editor(),
            Ask::Close | Ask::Discard => self.leave_prompt(),
            Ask::Problem(text) => self.error(text),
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
            Editing::Html(None) => {
                self.reopen_editor(Editing::Html(None), &text, NODE_GONE.into());
                vec![]
            }
            Editing::Html(Some(node)) => {
                self.remember_place(node);
                vec![Effect::Edit(Edit::Html { node, html: text })]
            }
            Editing::Storage { origin, item } => {
                self.notice(format!("고쳤습니다: {}", item.key));
                vec![Effect::SetStorage { origin, item: StorageItem { value: text, ..item } }]
            }
            Editing::Cookie { page, old } => {
                vec![Effect::SetCookie { page, old, original: session.original, text }]
            }
            Editing::Request(held) => self.submit_request(*held, text),
            Editing::Answer { pattern, file } => self.submit_answer(pattern, file, text),
            Editing::File { resource, sheet } => self.submit_file(resource, sheet, text),
            _ => vec![],
        }
    }

    /// Sources에서 연 파일을 고친다. 보던 줄에서 시작한다.
    pub(super) fn edit_file(&mut self) -> Vec<Effect> {
        let Some(code) = self.code() else { return vec![] };
        let (item, text) = (code.item.clone(), code.text.clone());
        if matches!(item, ExportItem::Original { .. }) {
            self.error("번들하기 전의 원본이라서 여기서는 고칠 수 없습니다. 에디터에서 고치세요");
            return vec![];
        }
        let at = code.rows.get(code.cursor).map_or(0, |r| r.range.start);
        let ExportItem::Resource { mut resource, sheet, .. } = item else { return vec![] };
        if resource.frame.is_empty() {
            // 멈춘 자리에서 연 파일도 목록에 있으면 고칠 수 있다.
            let Some(known) = self.sources.iter().find(|r| r.url == resource.url) else {
                self.error("파일이 아니라 페이지가 만든 코드라서 고칠 수 없습니다");
                return vec![];
            };
            resource = known.clone();
        }
        if self.fits_editor(&text) {
            self.begin_edit(Editing::File { resource, sheet }, &text);
            self.prompt.move_to(at);
        }
        vec![]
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
                    return vec![Effect::LoadCookie(item)];
                }
                if let Some(target) = &self.target {
                    let (origin, value) = (origin(&target.url).into(), item.value.clone());
                    self.begin_edit(Editing::Storage { origin, item }, &value);
                }
                vec![]
            }
            View::Network => self.edit_request(),
            View::Sources => match self.sources.get(self.cursor()).cloned() {
                Some(resource) => self.open_code(resource, None, true),
                None => vec![],
            },
            _ => self.wrong_view("e", "Elements, Network, Sources, Application"),
        }
    }

    pub(super) fn add_item(&mut self) -> Vec<Effect> {
        let area = match self.storage.get(self.cursor()) {
            Some(StorageRow::Header(area, _)) => *area,
            Some(StorageRow::Item(item)) => item.area,
            None => return vec![],
        };
        if let Some(target) = &self.target {
            let page = target.url.clone();
            self.begin_edit(Editing::Item { page, area }, "");
        }
        vec![]
    }

    pub(super) fn open_cookie(&mut self, old: Value, text: String) {
        let waiting = self.mode == Mode::Normal && self.popup.is_none() && self.view == View::Application;
        if let Some(target) = self.target.as_ref().filter(|_| waiting) {
            let page = target.url.clone();
            self.begin_edit(Editing::Cookie { page, old }, &text);
        }
    }

    pub(super) fn open_html(&mut self, node: NodeId, html: String) {
        // 기다리는 동안 다른 일을 시작했으면 방해하지 않는다.
        let waiting = self.mode == Mode::Normal && self.popup.is_none() && self.view == View::Elements;
        if !waiting || self.dom.rows().get(self.cursor()).is_none_or(|r| r.node != node) {
            return;
        }
        if html.len() > MAX_TEXT {
            let size = human_size(html.len() as u64);
            return self.error(format!("{size}라서 한 번에 고치기에는 너무 큽니다. 안쪽 요소를 고르세요"));
        }
        self.begin_edit(Editing::Html(Some(node)), &html);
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

    pub(super) fn history(&mut self, undo: bool) -> Vec<Effect> {
        let (from, to) = match undo {
            true => (&mut self.undoable, &mut self.redoable),
            false => (&mut self.redoable, &mut self.undoable),
        };
        let Some(session) = from.pop() else {
            self.error(if undo {
                "되돌릴 수정이 없습니다"
            } else {
                "다시 할 수정이 없습니다"
            });
            return vec![];
        };
        to.push(session);
        self.positions.in_flight += 1;
        vec![Effect::Edit(if undo { Edit::Undo(session) } else { Edit::Redo(session) })]
    }

    pub(super) fn on_edited(&mut self, edit: Edit, result: Result<(), String>) -> Vec<Effect> {
        let style = !matches!(edit, Edit::Html { .. } | Edit::Remove(_));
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
                let node = self.dom.contains(node).then_some(node);
                self.reopen_editor(Editing::Html(node), &html, String::new());
            }
            self.error(format!("고치지 못했습니다: {error}"));
            return vec![];
        }
        if !matches!(edit, Edit::Undo(_) | Edit::Redo(_)) {
            self.undoable.push(edit.session());
            self.redoable.clear();
        }
        if let Edit::Rule { selector, .. } = &edit {
            self.added_rule = Some(selector.clone());
        }
        self.notice(match edit {
            Edit::Rule { .. } => "규칙을 넣었습니다. a로 선언을 추가하세요. u로 되돌리기",
            Edit::Sheet { .. } => "고쳤습니다. 새로고침해도 유지됩니다. 목록에서 dd로 원래대로",
            Edit::Undo(_) => "되돌렸습니다. Ctrl-r로 다시 하기",
            Edit::Redo(_) => "다시 했습니다. u로 되돌리기",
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
        let (first, own) = (self.styles_all.is_empty(), !self.positions.ready());
        self.styles = brief;
        let before = std::mem::replace(&mut self.styles_all, all);
        let same = self.styles_of.replace(node) == Some(node);
        let last = self.styles.len().saturating_sub(self.page());
        self.styles_scroll = if same { self.styles_scroll.min(last) } else { 0 };
        if let Some(Popup::Styles { cursor, .. }) = &mut self.popup {
            *cursor = match first {
                true => first_editable(&self.styles_all),
                false if own => (*cursor).min(self.styles_all.len().saturating_sub(1)),
                false => follow_line(&before, &self.styles_all, *cursor),
            };
        }
        // `styled`가 비었으면 더 새로운 내용을 받아야 한다.
        if self.positions.in_flight == 0 && self.styled.is_some() {
            self.positions.stale = false;
            if let Some(added) = self.added_rule.take() {
                let title = format!("{added} {{");
                let empty = |w: &[StyleLine]| w[0].text == title && w[1].text == "}";
                let at = self.styles_all.windows(2).position(empty);
                match (at, &mut self.popup) {
                    (Some(at), Some(Popup::Styles { cursor, .. })) => *cursor = at,
                    (None, Some(Popup::Styles { .. })) => {
                        self.notice("규칙을 넣었지만 이 요소에는 맞지 않습니다. u로 되돌리기");
                    }
                    _ => {}
                }
            }
        }
        self.keep_styles_top();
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
                | Action::NewRule
        );
        match action {
            Action::Undo => return Some(self.history(true)),
            Action::Redo => return Some(self.history(false)),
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
        if action == Action::NewRule {
            let selector = self.dom.simple_selector(self.dom.selected).unwrap_or_default();
            self.begin_edit(Editing::Rule, &selector);
            return Some(vec![]);
        }
        let line = self.styles_all.get(cursor)?;
        let Some(block) = line.block.clone() else {
            self.error("페이지에 적힌 스타일만 고칠 수 있습니다. 위쪽 element.style에서 a로 덮어쓰세요");
            return Some(vec![]);
        };
        let Some(span) = line.span.clone() else {
            match action {
                Action::Open | Action::Edit if line.selector.is_some() => {
                    let (range, selector) = line.selector.clone().unwrap();
                    self.begin_edit(Editing::Selector { sheet: block.sheet.clone(), range }, &selector);
                }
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

    /// 입력 줄에서 고친 내용을 적용한다.
    pub(super) fn submit_line(&mut self, text: &str) -> Vec<Effect> {
        let Some(Session { what, original, .. }) = self.editing.take() else { return vec![] };
        let line = text.trim().replace('\n', " ");
        match what {
            Editing::Declaration { block, span } => self.submit_declaration(block, span, original, text),
            Editing::Selector { .. } | Editing::Rule if line.is_empty() => vec![],
            Editing::Selector { .. } if line == original => vec![],
            Editing::Selector { sheet, range } => {
                self.positions.in_flight += 1;
                vec![Effect::Edit(Edit::Selector { sheet, range, selector: line })]
            }
            Editing::Rule => {
                let page = self.target.as_ref().map(|t| t.id.clone());
                let Some(frame) = self.dom.frame_of(self.dom.selected).or(page) else { return vec![] };
                self.positions.in_flight += 1;
                vec![Effect::Edit(Edit::Rule { frame, selector: line })]
            }
            Editing::Item { .. } if line.is_empty() => vec![],
            Editing::Item { page, area } => match text.split_once('=').map(|(k, v)| (k.trim(), v)) {
                None | Some(("", _)) => {
                    self.begin_edit(Editing::Item { page, area }, text);
                    self.error("이름=값 형태로 입력하세요");
                    vec![]
                }
                Some(_) if area == Area::Cookies => {
                    let text = text.into();
                    vec![Effect::SetCookie { page, old: Value::Null, original: String::new(), text }]
                }
                Some((key, value)) => {
                    let (key, value) = (key.into(), value.into());
                    let item = StorageItem { area, key, value, scope: None, flags: String::new() };
                    self.notice(format!("넣었습니다: {}", item.key));
                    vec![Effect::SetStorage { origin: origin(&page).into(), item }]
                }
            },
            Editing::Condition(old) => self.submit_condition(old, line),
            Editing::Pattern(n) => self.submit_pattern(n, text),
            _ => vec![],
        }
    }

    fn submit_declaration(
        &mut self,
        block: Arc<Block>,
        span: Option<Range<usize>>,
        original: String,
        text: &str,
    ) -> Vec<Effect> {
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

/// 페이지가 바꾼 목록에서 커서가 있던 줄을 찾는다. 가까운 것을 고른다.
fn follow_line(before: &[StyleLine], after: &[StyleLine], cursor: usize) -> usize {
    let last = after.len().saturating_sub(1);
    let Some(old) = before.get(cursor).filter(|_| before.len() != after.len()) else {
        return cursor.min(last);
    };
    let same = after.iter().enumerate().filter(|(_, l)| l.text == old.text && l.source == old.source);
    // 뒤쪽 줄은 아래로 밀리거나 당겨진 만큼 함께 움직인다.
    let from_end = (cursor + after.len()).saturating_sub(before.len());
    let nearest = same.min_by_key(|(n, _)| n.abs_diff(cursor).min(n.abs_diff(from_end)));
    nearest.map_or(cursor.min(last), |(n, _)| n)
}

fn first_editable(lines: &[StyleLine]) -> usize {
    lines.iter().position(|l| l.block.is_some()).unwrap_or(0)
}
