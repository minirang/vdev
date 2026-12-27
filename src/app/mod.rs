//! 화면 상태와 갱신 규칙. I/O는 하지 않고 할 일을 `Effect`로 돌려준다.

pub mod console;
pub mod dom;
pub mod network;
pub mod popup;
pub mod ring;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

use crate::cdp::browser::Target;
use crate::cdp::client::CdpEvent;
use crate::input::keys::{Action, Keys, View};
use crate::input::line::{LineEdit, LineResult};
use crate::text::readable_url;
use console::{ConsoleEntry, Level, entry_from_event};
use dom::{DomChange, DomTree, Fold, NodeId};
use network::{NetworkLog, RequestEntry};
use popup::{Body, BodyState, Pager, Popup, describe, missing_body, next_hit};
use ring::Ring;

const BUSY: &str = "이전 입력을 실행하는 중입니다. Ctrl-c로 취소할 수 있습니다";

const HELP: &str = "\
어디서나
  1 2 3, Tab       Elements, Console, Network 전환
  j k, gg G        이동. Ctrl-d Ctrl-u는 반 페이지
  /  n N           검색, 다음, 이전. 상세 화면 안에서도 동작
  Enter            펼치기, 로그 전체 보기, 요청 상세
  yy               복사 (HTML, 로그나 객체의 JSON, 응답 본문)
  Esc, q           닫기, 종료

Elements
  h l              접기, 펼치기
  ys               CSS 선택자 복사
  /                텍스트, CSS 선택자, XPath로 검색

Console
  i                JS 입력. sh`명령`은 로컬 셸의 출력으로 바뀜
  위아래 화살표    이전 입력
  Ctrl-c           실행 취소

Network
  yc               curl 명령으로 복사

명령
  :w 파일          선택한 항목 저장. :w!는 덮어쓰기
  :!명령           선택한 항목을 로컬 명령의 표준 입력으로 넘김
  :tabs            다른 탭에 연결
  :clear           현재 로그 지우기
  :q               종료";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Normal,
    Insert,
    Command,
    Search,
}

pub enum Msg {
    /// `burst`는 붙여넣기로 들어온 키인지다.
    Key {
        key: KeyEvent,
        burst: bool,
    },
    Paste(String),
    Resize(u16, u16),
    Cdp {
        conn: u64,
        event: CdpEvent,
    },
    Closed {
        conn: u64,
        reason: String,
    },
    Done {
        conn: u64,
        outcome: Outcome,
    },
}

#[derive(Debug)]
pub enum Outcome {
    Attached(Target),
    AttachFailed(String),
    Document(Result<Value, String>),
    Attributes(Vec<(NodeId, Value)>),
    Hits {
        query: String,
        result: Result<Vec<NodeId>, String>,
    },
    Evaluated(Result<ConsoleEntry, String>),
    Body {
        serial: u64,
        result: Result<Body, String>,
    },
    Exported(Result<Exported, String>),
    /// `:!`로 실행한 명령의 출력.
    Piped(Result<String, String>),
    Tabs(Result<Vec<Target>, String>),
    Failed(String),
}

#[derive(Debug)]
pub enum Exported {
    Copied { chars: usize },
    CopiedCurl { shell: &'static str },
    Wrote { path: PathBuf, bytes: usize },
    Output(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExportItem {
    OuterHtml(NodeId),
    RemoteJson { object_id: String, fallback: String },
    Body(String),
    Curl(Box<RequestEntry>),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    Clipboard,
    File {
        path: PathBuf,
        force: bool,
    },
    /// 사용자가 입력한 로컬 명령. `:!`로만 만든다.
    Pipe(String),
    Popup,
}

#[derive(Debug, PartialEq)]
pub enum Effect {
    LoadDocument,
    RequestChildren(NodeId),
    RefreshAttributes(Vec<NodeId>),
    Highlight(NodeId),
    HideHighlight,
    SearchDom(String),
    /// 사용자가 입력한 JS. `sh` 구문이 들어 있으면 로컬 명령을 실행하므로 Insert 제출로만 만든다.
    Eval(String),
    /// 돌고 있는 `Eval`이나 `Destination::Pipe`를 중단한다.
    Cancel,
    FetchBody {
        serial: u64,
        id: String,
    },
    Export {
        item: ExportItem,
        to: Destination,
    },
    ListTabs,
    Attach {
        target: Target,
        conn: u64,
    },
    Quit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchState {
    pub query: String,
    pub total: usize,
    pub current: usize,
}

pub struct App {
    pub view: View,
    pub mode: Mode,
    pub dom: DomTree,
    pub console: Ring<ConsoleEntry>,
    pub network: NetworkLog,
    pub prompt: LineEdit,
    pub popup: Option<Popup>,
    pub status: String,
    pub status_is_error: bool,
    pub target: Option<Target>,
    /// 연결할 때마다 늘어난다. 이전 연결에서 늦게 온 메시지를 거르는 데 쓴다.
    pub conn: u64,
    /// 사용자가 실행한 JS나 로컬 명령이 돌고 있다. 한 번에 하나만 실행한다.
    pub running: bool,
    /// Elements는 `dom.selected`를 쓴다.
    cursors: [usize; 3],
    offsets: [usize; 3],
    /// 맨 아래로 내려가면 새 항목을 따라가고, 위로 가거나 검색하면 멈춘다.
    following: [bool; 3],
    searches: [Option<SearchState>; 3],
    hits: Vec<NodeId>,
    /// DOM 검색을 기다리는 동안 문서가 바뀌었는지.
    search_is_stale: bool,
    highlighted: Option<NodeId>,
    size: (u16, u16),
    keys: Keys,
    history: Vec<String>,
    history_at: usize,
    draft: String,
}

impl Default for App {
    fn default() -> Self {
        App::new()
    }
}

impl App {
    pub fn new() -> App {
        App {
            view: View::Elements,
            mode: Mode::Normal,
            dom: DomTree::default(),
            console: Ring::default(),
            network: NetworkLog::default(),
            prompt: LineEdit::default(),
            popup: None,
            status: String::new(),
            status_is_error: false,
            target: None,
            conn: 0,
            running: false,
            cursors: [0; 3],
            offsets: [0; 3],
            following: [true; 3],
            searches: [None, None, None],
            hits: Vec::new(),
            search_is_stale: false,
            highlighted: None,
            size: (80, 24),
            keys: Keys::default(),
            history: Vec::new(),
            history_at: 0,
            draft: String::new(),
        }
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let mut effects = match msg {
            Msg::Key { key, burst } => self.on_key(key, burst),
            Msg::Paste(text) => {
                self.on_paste(&text);
                vec![]
            }
            Msg::Resize(width, height) => {
                self.size = (width, height);
                if let Some(Popup::Request { pager, .. } | Popup::Output { pager }) = &mut self.popup {
                    pager.layout(width.into());
                    pager.scroll_by(0, usize::from(height.saturating_sub(2)).max(1));
                }
                vec![]
            }
            Msg::Cdp { conn, event } if conn == self.conn => self.on_event(&event),
            Msg::Closed { conn, reason } if conn == self.conn => {
                self.target = None;
                self.highlighted = None;
                self.error(format!("{reason}. :tabs로 다른 탭에 연결하세요"));
                vec![]
            }
            Msg::Done { conn, outcome } if conn == self.conn => self.on_outcome(outcome),
            Msg::Cdp { .. } | Msg::Closed { .. } | Msg::Done { .. } => vec![],
        };
        self.sync_highlight(&mut effects);
        effects
    }

    /// 새 탭에 연결한다. 이전 탭의 기록은 지운다.
    pub fn attach(&mut self, target: Target) -> Vec<Effect> {
        self.conn += 1;
        self.dom = DomTree::default();
        self.console.clear();
        self.network.clear();
        self.cursors = [0; 3];
        self.offsets = [0; 3];
        self.following = [true; 3];
        self.searches = [None, None, None];
        self.popup = None;
        self.target = None;
        self.highlighted = None;
        self.notice(format!("연결하는 중: {}", target.url));
        let cancel = std::mem::take(&mut self.running).then_some(Effect::Cancel);
        cancel.into_iter().chain([Effect::Attach { target, conn: self.conn }]).collect()
    }

    pub fn cursor(&self) -> usize {
        match self.view {
            View::Elements => self.dom.row_of(self.dom.selected).unwrap_or(0),
            view => self.cursors[view as usize],
        }
    }

    /// 화면 맨 위에 보일 행. 커서가 화면을 벗어난 만큼만 움직인다.
    pub fn offset(&self) -> usize {
        let (cursor, page) = (self.cursor(), self.page());
        let offset = self.offsets[self.view as usize].min(self.len().saturating_sub(page));
        offset.clamp((cursor + 1).saturating_sub(page), cursor)
    }

    /// 탭 줄과 상태 줄을 뺀 높이.
    pub fn page(&self) -> usize {
        usize::from(self.size.1.saturating_sub(2)).max(1)
    }

    pub fn search(&self) -> Option<&SearchState> {
        if let Some(Popup::Request { pager, .. } | Popup::Output { pager }) = &self.popup {
            return pager.search.as_ref();
        }
        self.searches[self.view as usize].as_ref()
    }

    pub fn pending_key(&self) -> Option<char> {
        self.keys.pending()
    }

    fn len(&self) -> usize {
        self.len_of(self.view)
    }

    fn len_of(&self, view: View) -> usize {
        match view {
            View::Elements => self.dom.rows().len(),
            View::Console => self.console.len(),
            View::Network => self.network.entries().len(),
        }
    }

    fn notice(&mut self, text: impl Into<String>) {
        self.status = text.into();
        self.status_is_error = false;
    }

    fn error(&mut self, text: impl Into<String>) {
        self.status = text.into();
        self.status_is_error = true;
    }

    fn sync_highlight(&mut self, effects: &mut Vec<Effect>) {
        let visible = self.view == View::Elements && self.target.is_some();
        let wanted = if visible { self.dom.element_for(self.dom.selected) } else { None };
        if wanted != self.highlighted {
            effects.push(wanted.map_or(Effect::HideHighlight, Effect::Highlight));
            self.highlighted = wanted;
        }
    }

    // --- 입력 ---

    fn on_key(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        self.offsets[self.view as usize] = self.offset();
        if !burst {
            self.notice("");
        }
        let effects = match self.mode {
            Mode::Normal => match self.keys.feed(key) {
                // 붙여넣은 글자에 q가 들어 있어도 기록을 잃지 않게 한다.
                Some(Action::Quit) if burst => vec![],
                Some(action) => self.act(action),
                None => vec![],
            },
            _ => self.edit(key, burst),
        };
        self.offsets[self.view as usize] = self.offset();
        effects
    }

    fn on_paste(&mut self, text: &str) {
        if self.mode != Mode::Normal {
            self.prompt.insert(text);
            if text.contains(['\n', '\r']) {
                self.warn_about_paste();
            }
        }
    }

    fn warn_about_paste(&mut self) {
        self.notice("붙여넣은 줄바꿈은 실행하지 않습니다. 확인한 뒤 Enter를 누르세요");
    }

    fn edit(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        let interrupt = key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL;
        if interrupt && self.running {
            return vec![Effect::Cancel];
        }
        let erased =
            key.code == KeyCode::Backspace && self.prompt.text().is_empty() && self.mode != Mode::Insert;
        if interrupt || erased {
            self.leave_prompt();
            return vec![];
        }
        if self.mode == Mode::Insert && matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.recall(key.code == KeyCode::Up);
            return vec![];
        }
        match self.prompt.feed(key, burst) {
            LineResult::Editing => {
                if key.code == KeyCode::Enter {
                    self.warn_about_paste();
                }
                vec![]
            }
            LineResult::Cancel => {
                self.leave_prompt();
                vec![]
            }
            LineResult::Submit(text) => match std::mem::replace(&mut self.mode, Mode::Normal) {
                Mode::Command => self.run_command(text.trim()),
                Mode::Search => self.start_search(text),
                mode => {
                    self.mode = mode;
                    self.evaluate(text)
                }
            },
        }
    }

    fn enter_prompt(&mut self, mode: Mode) {
        self.mode = mode;
        let text = if mode == Mode::Insert { std::mem::take(&mut self.draft) } else { String::new() };
        self.prompt.set(&text);
        self.history_at = self.history.len();
    }

    fn leave_prompt(&mut self) {
        let text = self.prompt.take();
        if self.mode == Mode::Insert {
            self.draft = text;
        }
        self.mode = Mode::Normal;
    }

    fn recall(&mut self, older: bool) {
        let at = if older { self.history_at.saturating_sub(1) } else { self.history_at + 1 };
        let at = at.min(self.history.len());
        if at == self.history_at {
            return;
        }
        if self.history_at == self.history.len() {
            self.draft = self.prompt.take();
        }
        match self.history.get(at) {
            Some(text) => self.prompt.set(text),
            None => self.prompt.set(&std::mem::take(&mut self.draft)),
        }
        self.history_at = at;
    }

    fn evaluate(&mut self, source: String) -> Vec<Effect> {
        if source.trim().is_empty() {
            return vec![];
        }
        let problem = match (&self.target, self.running) {
            (None, _) => Some("연결된 탭이 없습니다. :tabs로 탭을 고르세요"),
            (_, true) => Some(BUSY),
            _ => None,
        };
        if let Some(problem) = problem {
            self.prompt.set(&source);
            self.error(problem);
            return vec![];
        }
        if self.history.last() != Some(&source) {
            self.history.push(source.clone());
        }
        self.history_at = self.history.len();
        self.draft.clear();
        self.push_console(ConsoleEntry::new(Level::Input, source.trim_end()));
        self.cursors[View::Console as usize] = self.console.len() - 1;
        self.following[View::Console as usize] = true;
        self.running = true;
        vec![Effect::Eval(source)]
    }

    fn run_command(&mut self, line: &str) -> Vec<Effect> {
        if let Some(command) = line.strip_prefix('!') {
            if command.trim().is_empty() {
                self.error("실행할 명령을 입력하세요. 예: :!jq .");
                return vec![];
            }
            if self.running {
                self.error(BUSY);
                return vec![];
            }
            let effects = self.export(Destination::Pipe(command.trim().into()));
            self.running = !effects.is_empty();
            return effects;
        }
        let (name, argument) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        match name {
            "" => {}
            "q" | "q!" | "quit" => return vec![Effect::Quit],
            "tabs" => return vec![Effect::ListTabs],
            "help" => self.show_output(HELP.into()),
            "w" | "w!" if argument.trim().is_empty() => {
                self.error("파일 이름을 입력하세요. 예: :w page.html")
            }
            "w" | "w!" => {
                return self.export(Destination::File { path: argument.trim().into(), force: name == "w!" });
            }
            "clear" => {
                match self.view {
                    View::Elements => return self.wrong_view(":clear", "Console과 Network"),
                    View::Console => self.console.clear(),
                    View::Network => self.network.clear(),
                }
                self.cursors[self.view as usize] = 0;
                self.following[self.view as usize] = true;
                self.searches[self.view as usize] = None;
                self.popup = None;
            }
            _ => self.error(format!("알 수 없는 명령입니다: {name}. :help로 목록을 볼 수 있습니다")),
        }
        vec![]
    }

    fn wrong_view(&mut self, key: &str, views: &str) -> Vec<Effect> {
        self.error(format!("{key}는 {views}에서 쓸 수 있습니다"));
        vec![]
    }

    // --- Normal 모드 ---

    fn act(&mut self, action: Action) -> Vec<Effect> {
        if action == Action::Interrupt {
            if self.running {
                return vec![Effect::Cancel];
            }
            self.notice("끝내려면 :q 또는 q를 누르세요");
            return vec![];
        }
        if self.popup.is_some() {
            return self.act_in_popup(action);
        }
        let half = (self.page() / 2).max(1) as isize;
        match action {
            Action::Quit => return vec![Effect::Quit],
            Action::Show(view) => self.view = view,
            Action::NextView => {
                self.view = match self.view {
                    View::Elements => View::Console,
                    View::Console => View::Network,
                    View::Network => View::Elements,
                }
            }
            Action::Down => self.step(1),
            Action::Up => self.step(-1),
            Action::HalfDown => self.step(half),
            Action::HalfUp => self.step(-half),
            Action::Top => self.step(isize::MIN),
            Action::Bottom => self.step(isize::MAX),
            Action::Left if self.view == View::Elements => self.fold(),
            Action::Right if self.view == View::Elements => return self.unfold(),
            Action::Open => return self.open(),
            Action::Insert if self.view == View::Console => self.enter_prompt(Mode::Insert),
            Action::Insert => return self.wrong_view("i", "Console"),
            Action::Help => self.show_output(HELP.into()),
            Action::Command => self.enter_prompt(Mode::Command),
            Action::Search => self.enter_prompt(Mode::Search),
            Action::NextHit => self.jump(true),
            Action::PrevHit => self.jump(false),
            Action::Yank => return self.export(Destination::Clipboard),
            Action::YankSelector if self.view == View::Elements => match self.dom.selector(self.dom.selected)
            {
                Some(text) => return copy(ExportItem::Text(text)),
                None => self.error("선택한 요소가 없습니다"),
            },
            Action::YankSelector => return self.wrong_view("ys", "Elements"),
            Action::YankCurl if self.view == View::Network => return self.yank_curl(),
            Action::YankCurl => return self.wrong_view("yc", "Network"),
            Action::Escape => self.searches[self.view as usize] = None,
            Action::Left | Action::Right | Action::Interrupt => {}
        }
        vec![]
    }

    fn act_in_popup(&mut self, action: Action) -> Vec<Effect> {
        let page = self.page();
        let half = (page / 2).max(1) as isize;
        let delta = match action {
            Action::Down => 1,
            Action::Up => -1,
            Action::HalfDown => half,
            Action::HalfUp => -half,
            Action::Top => isize::MIN,
            Action::Bottom => isize::MAX,
            Action::Quit | Action::Escape => {
                self.popup = None;
                return vec![];
            }
            Action::Show(_) | Action::NextView => {
                self.popup = None;
                return self.act(action);
            }
            Action::Command => {
                self.enter_prompt(Mode::Command);
                return vec![];
            }
            Action::Search if !matches!(self.popup, Some(Popup::Tabs { .. })) => {
                self.enter_prompt(Mode::Search);
                return vec![];
            }
            Action::NextHit | Action::PrevHit => {
                self.jump(action == Action::NextHit);
                return vec![];
            }
            Action::Yank => return self.export(Destination::Clipboard),
            Action::YankCurl if matches!(self.popup, Some(Popup::Request { .. })) => return self.yank_curl(),
            Action::Open => {
                return match self.popup.take() {
                    Some(Popup::Tabs { mut targets, cursor }) => self.attach(targets.swap_remove(cursor)),
                    popup => {
                        self.popup = popup;
                        vec![]
                    }
                };
            }
            _ => return vec![],
        };
        match &mut self.popup {
            Some(Popup::Tabs { targets, cursor }) => {
                *cursor = cursor.saturating_add_signed(delta).min(targets.len() - 1);
            }
            Some(Popup::Request { pager, .. } | Popup::Output { pager }) => pager.scroll_by(delta, page),
            None => {}
        }
        vec![]
    }

    fn step(&mut self, delta: isize) {
        let Some(last) = self.len().checked_sub(1) else { return };
        let row = self.cursor().saturating_add_signed(delta).min(last);
        match self.view {
            View::Elements => self.dom.selected = self.dom.rows()[row].node,
            view => {
                self.cursors[view as usize] = row;
                self.following[view as usize] = delta > 0 && row == last;
            }
        }
    }

    fn selected_fold(&self) -> Option<(NodeId, Fold)> {
        self.dom.rows().get(self.cursor()).map(|row| (row.node, row.fold))
    }

    fn fold(&mut self) {
        match self.selected_fold() {
            Some((node, Fold::Open)) => self.dom.collapse(node),
            Some((node, _)) => {
                if let Some(parent) = self.dom.parent(node) {
                    self.dom.selected = parent;
                }
            }
            None => {}
        }
    }

    fn unfold(&mut self) -> Vec<Effect> {
        match self.selected_fold() {
            Some((node, Fold::Closed)) if self.dom.expand(node) => {
                return vec![Effect::RequestChildren(node)];
            }
            Some((_, Fold::Open)) => {
                let (cursor, rows) = (self.cursor(), self.dom.rows());
                if rows.get(cursor + 1).is_some_and(|next| next.depth > rows[cursor].depth) {
                    self.step(1);
                }
            }
            _ => {}
        }
        vec![]
    }

    fn open(&mut self) -> Vec<Effect> {
        match self.view {
            View::Elements => match self.selected_fold() {
                Some((node, Fold::Open)) => {
                    self.dom.collapse(node);
                    vec![]
                }
                _ => self.unfold(),
            },
            View::Console => match self.current_item() {
                Ok(ExportItem::Text(text)) => {
                    self.show_output(text);
                    vec![]
                }
                Ok(item) => vec![Effect::Export { item, to: Destination::Popup }],
                Err(_) => vec![],
            },
            View::Network => {
                let Some(serial) = self.selected_request().map(|r| r.serial) else { return vec![] };
                let pager = Pager::new(String::new(), 1);
                self.popup = Some(Popup::Request { serial, body: BodyState::Waiting, pager });
                self.refresh_request()
            }
        }
    }

    fn show_output(&mut self, text: String) {
        self.popup = Some(Popup::Output { pager: Pager::new(text, self.size.0.into()) });
    }

    /// 열려 있는 요청 상세를 다시 만들고, 응답이 끝났으면 본문을 요청한다.
    fn refresh_request(&mut self) -> Vec<Effect> {
        let Some(Popup::Request { serial, body, pager }) = &mut self.popup else { return vec![] };
        let Some(request) = self.network.find(*serial) else { return vec![] };
        let mut effects = Vec::new();
        if matches!(body, BodyState::Waiting) && missing_body(request).is_none() {
            *body = BodyState::Loading;
            effects.push(Effect::FetchBody { serial: *serial, id: request.id.clone() });
        }
        pager.text = describe(request, body);
        pager.layout(self.size.0.into());
        effects
    }

    // --- 검색 ---

    fn start_search(&mut self, query: String) -> Vec<Effect> {
        let query = query.trim();
        if query.is_empty() {
            self.jump(true);
            return vec![];
        }
        if self.popup.is_some() {
            self.jump_in_popup(query, true);
            return vec![];
        }
        if self.view == View::Elements {
            self.notice(format!("찾는 중: {query}"));
            self.search_is_stale = false;
            return vec![Effect::SearchDom(query.into())];
        }
        self.searches[self.view as usize] = Some(SearchState { query: query.into(), total: 0, current: 0 });
        self.jump(true);
        vec![]
    }

    fn jump(&mut self, forward: bool) {
        let Some(mut state) = self.search().cloned() else {
            self.error("검색어가 없습니다. /로 검색하세요");
            return;
        };
        if self.popup.is_some() {
            return self.jump_in_popup(&state.query, forward);
        }
        if self.view == View::Elements {
            self.hits.retain(|id| self.dom.contains(*id));
            state.total = self.hits.len();
            if state.total > 0 {
                let step = if forward { 1 } else { state.total - 1 };
                state.current = (state.current.min(state.total) - 1 + step) % state.total + 1;
                self.select_hit(self.hits[state.current - 1]);
            }
        } else {
            let hits = self.log_hits(&state.query);
            state.total = hits.len();
            if let Some(next) = next_hit(&hits, Some(self.cursor()), forward) {
                state.current = next + 1;
                self.cursors[self.view as usize] = hits[next];
                self.following[self.view as usize] = false;
                self.center();
            }
        }
        if state.total == 0 {
            self.error(format!("찾을 수 없습니다: {}", state.query));
            self.searches[self.view as usize] = None;
        } else {
            self.searches[self.view as usize] = Some(state);
        }
    }

    fn select_hit(&mut self, node: NodeId) {
        self.dom.reveal(node);
        self.dom.selected = node;
        if self.view == View::Elements {
            self.center();
        }
    }

    /// 커서가 화면 밖으로 나갔으면 가운데로 오게 한다.
    fn center(&mut self) {
        let (cursor, page) = (self.cursor(), self.page());
        let offset = &mut self.offsets[self.view as usize];
        if !(*offset..*offset + page).contains(&cursor) {
            *offset = cursor.saturating_sub(page / 2);
        }
    }

    fn jump_in_popup(&mut self, query: &str, forward: bool) {
        let page = self.page();
        if let Some(Popup::Request { pager, .. } | Popup::Output { pager }) = &mut self.popup
            && !pager.find(query, forward, page)
        {
            self.error(format!("찾을 수 없습니다: {query}"));
        }
    }

    fn log_hits(&self, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        let matches = |text: String| text.to_lowercase().contains(&query);
        let found: Vec<bool> = match self.view {
            View::Console => {
                self.console.iter().map(|e| matches(format!("{} {}", e.text, e.source))).collect()
            }
            _ => {
                let row = |r: &RequestEntry| {
                    let status = r.http_status.map(|s| s.to_string()).unwrap_or_default();
                    format!("{} {status} {} {} {}", r.method, r.kind, r.url, readable_url(&r.url))
                };
                self.network.entries().iter().map(|r| matches(row(r))).collect()
            }
        };
        found.iter().enumerate().filter(|(_, hit)| **hit).map(|(n, _)| n).collect()
    }

    // --- 내보내기 ---

    fn selected_request(&self) -> Option<&RequestEntry> {
        match &self.popup {
            Some(Popup::Request { serial, .. }) => self.network.find(*serial),
            _ => self.network.entries().get(self.cursors[View::Network as usize]),
        }
    }

    fn current_item(&self) -> Result<ExportItem, String> {
        let nothing = || "선택한 항목이 없습니다".to_string();
        match (&self.popup, self.view) {
            (Some(Popup::Tabs { .. }), _) => Err(nothing()),
            (Some(Popup::Output { pager }), _) => Ok(ExportItem::Text(pager.text.clone())),
            (Some(Popup::Request { .. }), _) | (None, View::Network) => {
                let request = self.selected_request().ok_or_else(nothing)?;
                missing_body(request).map_or(Ok(ExportItem::Body(request.id.clone())), Err)
            }
            (None, View::Elements) => {
                let row = self.dom.rows().get(self.cursor()).ok_or_else(nothing)?;
                Ok(ExportItem::OuterHtml(row.node))
            }
            (None, View::Console) => {
                let entry = self.console.get(self.cursor()).ok_or_else(nothing)?;
                let text = entry.text.clone();
                Ok(match &entry.object_id {
                    Some(id) => ExportItem::RemoteJson { object_id: id.clone(), fallback: text },
                    None => ExportItem::Text(text),
                })
            }
        }
    }

    fn export(&mut self, to: Destination) -> Vec<Effect> {
        match self.current_item() {
            Ok(item) => vec![Effect::Export { item, to }],
            Err(problem) => {
                self.error(problem);
                vec![]
            }
        }
    }

    fn yank_curl(&mut self) -> Vec<Effect> {
        match self.selected_request() {
            Some(request) => copy(ExportItem::Curl(Box::new(request.clone()))),
            None => {
                self.error("선택한 요청이 없습니다");
                vec![]
            }
        }
    }

    // --- 브라우저에서 온 메시지 ---

    /// 새 항목을 따라갈지. 항목을 고르는 중에는 대상이 바뀌지 않게 멈춘다.
    fn follows(&self, view: View) -> bool {
        let choosing = self.popup.is_some()
            || self.keys.pending().is_some()
            || matches!(self.mode, Mode::Command | Mode::Search);
        self.following[view as usize] && !choosing
    }

    fn after_push(&mut self, view: View, follow: bool, dropped: bool) {
        let v = view as usize;
        if dropped {
            self.cursors[v] = self.cursors[v].saturating_sub(1);
            self.offsets[v] = self.offsets[v].saturating_sub(1);
        }
        if follow {
            self.cursors[v] = self.len_of(view).saturating_sub(1);
        }
    }

    fn push_console(&mut self, entry: ConsoleEntry) {
        let follow = self.follows(View::Console);
        let dropped = self.console.push(entry);
        self.after_push(View::Console, follow, dropped);
    }

    fn on_event(&mut self, event: &CdpEvent) -> Vec<Effect> {
        let CdpEvent { method, params } = event;
        let main_frame = |id: &Value| self.target.as_ref().is_some_and(|t| *id == *t.id);
        match method.split_once('.').map_or("", |(domain, _)| domain) {
            "DOM" => match self.dom.apply(method, params) {
                DomChange::Reload => {
                    self.dom = DomTree::default();
                    self.searches[View::Elements as usize] = None;
                    self.search_is_stale = true;
                    self.highlighted = None;
                    return vec![Effect::LoadDocument];
                }
                DomChange::StaleAttributes(ids) => return vec![Effect::RefreshAttributes(ids)],
                DomChange::None | DomChange::Updated => {}
            },
            "Network" => {
                let follow = self.follows(View::Network);
                let dropped = self.network.apply(method, params);
                self.after_push(View::Network, follow, dropped);
                if let Some(Popup::Request { serial, .. }) = self.popup
                    && self.network.find(serial).is_some_and(|r| params["requestId"] == *r.id)
                {
                    return self.refresh_request();
                }
            }
            "Page" => {
                let url = match method.as_str() {
                    "Page.frameNavigated" if params["frame"]["parentId"].is_null() => &params["frame"]["url"],
                    "Page.navigatedWithinDocument" if main_frame(&params["frameId"]) => &params["url"],
                    _ => &Value::Null,
                };
                if let (Some(url), Some(target)) = (url.as_str(), &mut self.target) {
                    target.url = url.into();
                }
            }
            "Inspector" if method == "Inspector.targetCrashed" => {
                self.error("페이지가 비정상 종료됐습니다. 브라우저에서 새로고침하세요");
            }
            _ => {
                if let Some(entry) = entry_from_event(method, params) {
                    self.push_console(entry);
                }
            }
        }
        vec![]
    }

    fn on_outcome(&mut self, outcome: Outcome) -> Vec<Effect> {
        match outcome {
            Outcome::Attached(target) => {
                let name =
                    if target.title.is_empty() { readable_url(&target.url) } else { target.title.clone() };
                self.notice(format!("연결했습니다: {name}  (?로 도움말)"));
                self.target = Some(target);
                return vec![Effect::LoadDocument];
            }
            Outcome::AttachFailed(error) => self.error(format!("{error}. :tabs로 다시 고르세요")),
            Outcome::Document(Ok(document)) => {
                self.dom = DomTree::from_document(&document["root"]);
                self.highlighted = None;
            }
            Outcome::Attributes(list) => {
                for (id, attributes) in list {
                    self.dom.set_attributes(id, &attributes);
                }
            }
            Outcome::Hits { query, .. } if std::mem::take(&mut self.search_is_stale) => {
                return vec![Effect::SearchDom(query)];
            }
            Outcome::Hits { query, result: Ok(ids) } => {
                self.hits = ids.into_iter().filter(|id| self.dom.contains(*id)).collect();
                let slot = &mut self.searches[View::Elements as usize];
                match self.hits.first().copied() {
                    Some(first) => {
                        *slot = Some(SearchState { query, total: self.hits.len(), current: 1 });
                        self.select_hit(first);
                        self.notice("");
                    }
                    None => {
                        *slot = None;
                        self.error(format!("찾을 수 없습니다: {query}"));
                    }
                }
            }
            Outcome::Evaluated(result) => {
                if std::mem::take(&mut self.running) {
                    self.push_console(result.unwrap_or_else(|error| ConsoleEntry::new(Level::Error, error)));
                }
            }
            Outcome::Body { serial, result } => {
                if let Some(Popup::Request { serial: shown, body, .. }) = &mut self.popup
                    && *shown == serial
                {
                    *body = BodyState::Ready(result);
                    return self.refresh_request();
                }
            }
            Outcome::Exported(Ok(Exported::Copied { chars })) => {
                self.notice(format!("{chars}자를 복사했습니다"))
            }
            Outcome::Exported(Ok(Exported::CopiedCurl { shell })) => {
                self.notice(format!("{shell}에서 실행할 curl 명령을 복사했습니다"));
            }
            Outcome::Exported(Ok(Exported::Wrote { path, bytes })) => {
                self.notice(format!("{}에 {bytes}바이트를 썼습니다", path.display()));
            }
            Outcome::Exported(Ok(Exported::Output(text))) => self.show_output(text),
            Outcome::Piped(result) => {
                if std::mem::take(&mut self.running) {
                    match result {
                        Ok(text) if text.is_empty() => self.notice("명령이 출력 없이 끝났습니다"),
                        Ok(text) => self.show_output(text),
                        Err(error) if error.contains('\n') => self.show_output(error),
                        Err(error) => self.error(error),
                    }
                }
            }
            Outcome::Tabs(Ok(targets)) if targets.is_empty() => self.error("열린 탭이 없습니다"),
            Outcome::Tabs(Ok(targets)) => {
                let current = self.target.as_ref().map(|t| &t.id);
                let cursor = targets.iter().position(|t| Some(&t.id) == current).unwrap_or(0);
                self.popup = Some(Popup::Tabs { targets, cursor });
            }
            Outcome::Document(Err(error))
            | Outcome::Hits { result: Err(error), .. }
            | Outcome::Exported(Err(error))
            | Outcome::Tabs(Err(error))
            | Outcome::Failed(error) => self.error(error),
        }
        vec![]
    }
}

fn copy(item: ExportItem) -> Vec<Effect> {
    vec![Effect::Export { item, to: Destination::Clipboard }]
}
