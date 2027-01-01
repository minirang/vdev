//! 화면 상태와 갱신 규칙. I/O는 하지 않고 할 일을 `Effect`로 돌려준다.

pub mod code;
pub mod complete;
pub mod console;
pub mod debug;
pub mod dom;
pub mod edit;
pub mod emulate;
pub mod intercept;
mod live;
pub mod network;
pub mod panels;
pub mod places;
pub mod popup;
pub mod ring;
pub mod sourcemap;
pub mod styles;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

use crate::cdp::browser::{Target, normalize_url};
use crate::cdp::client::CdpEvent;
use crate::cdp::tab::{FrameNo, split_tag};
use crate::input::keys::{Action, Keys, View, from_hangul};
use crate::input::line::{LineEdit, LineResult};
use crate::text::{human_size, origin, pretty_json, readable_url};
use complete::{Completer, Name};
use console::{ConsoleEntry, Level, entry_from_event};
use debug::{Breakpoint, Debugger, Property, Step};
use dom::{DomChange, DomTree, Fold, NodeId};
use edit::{Edit, Place as NodePlace, Positions, Session};
use emulate::{Device, Speed};
use intercept::{Interceptor, Reply, Verdict};
use live::{Live, Viewing};
use network::{NetworkLog, RequestEntry};
use panels::{Area, Metrics, Resource, StorageItem, StorageRow};
use places::{Place, Places};
use popup::{Body, BodyState, Pager, Popup, describe, missing_body, next_hit};
use ring::Ring;
use sourcemap::SourceMap;
use styles::{StyleLine, style_lines};

const BUSY: &str = "이전 입력을 실행하는 중입니다. Ctrl-c로 취소할 수 있습니다";

const HELP: &str = "\
어디서나
  1 ~ 6, Tab, gt   탭 전환. Shift-Tab, gT는 반대로
  j k, gg G        이동. Ctrl-d Ctrl-u는 반 페이지, Ctrl-f Ctrl-b는 한 페이지
  zz zt zb, :120   커서를 화면 가운데, 위, 아래로. 120번째 줄로 이동
  /  n N           검색, 다음, 이전. 상세 화면 안에서도 동작
  Enter            펼치기, 로그 전체 보기, 요청 상세
  yy               복사 (HTML, 로그나 객체의 JSON, 응답 본문)
  r  R             새로고침, 캐시 없이 새로고침
  Esc, q           닫기. 목록에서 q를 두 번 누르면 종료

1 Elements
  h l              접기, 펼치기
  v                잘린 줄까지 HTML 전체 보기
  e                HTML 고치기
  dd               요소 지우기
  u  Ctrl-r        고친 HTML과 스타일 되돌리기, 다시 하기
  ys               CSS 선택자 복사
  /                텍스트, CSS 선택자, XPath로 검색
  s                스타일 고치기
  J K              Styles 패널 스크롤 (폭 100칸 이상에서 보임)

스타일 화면 (s)
  Enter            선언이나 선택자 고치기. 선언을 비우면 지움
  a                커서가 있는 규칙에 선언 추가
  o                새 규칙 추가
  Space            켜고 끄기
  dd               선언 지우기
  Ctrl-a  Ctrl-x   숫자 올리기, 내리기
  v                전체 보기

2 Console
  i                JS 입력 (어느 탭에서나). sh`명령`은 로컬 셸의 출력으로 바뀜
  위아래 화살표    이전 입력. :와 /에서도
  Ctrl-c           실행 취소
  f F              수준 필터

  s                JS를 실행할 곳 고르기. 페이지, iframe, 워커
  Tab              입력 중에 뜬 목록에서 완성. 아래 화살표나 Ctrl-n으로 고르기

3 Network
  f F              종류 필터
  yc               curl 명령으로 복사
  e                응답 바꾸기. 첫 줄은 상태 코드, 그 아래 헤더, 빈 줄, 본문
  x                이 주소의 요청 막기. 한 번 더 누르면 풀기
  b                이 주소의 다음 요청부터 보내기 전에 멈추기
  e  c  dd         멈춘 요청(STOP)을 고쳐서 보내기, 그대로 보내기, 취소
  s                규칙 목록. a 추가, Enter 고치기, Space 켜고 끄기, dd 지우기

4 Sources
  Enter            파일 열기
  e                파일 고치기. r로 새로고침하면 적용
  dd               목록에서, 고친 파일을 원래대로
  b                연 파일에서 중단점 걸기와 지우기
  B                조건 중단점. 예: count > 3
  s                호출 스택과 변수, 중단점 목록. Enter로 펼치거나 이동
  i                멈춘 자리의 변수를 콘솔에서 쓰기

멈췄을 때
  c, F8            계속
  J, F10           다음 줄
  L, F11           함수 안으로
  H, Shift-F11     함수 밖으로

5 Application
  Enter            값 보기
  e                값 고치기. 쿠키는 이름과 속성까지
  a                항목 추가
  dd               항목 지우기

6 Performance      1초마다 갱신

편집기 (e)         Vim처럼 노멀 모드에서 시작
  i a o A I O      입력 모드. Esc로 나옴
  w b e f t 0 $ %  이동. gg G { }, 숫자를 앞에 붙일 수 있음
  d c y x p . u    지우기, 바꾸기, 복사. ciw, di(, ct, 같은 것도 됨
  /  n N           검색
  :w, ZZ, Ctrl-s   적용하고 닫기
  :q, :q!          닫기, 고친 내용 버리고 닫기

명령
  :goto 주소       페이지 이동
  :w 파일          선택한 항목 저장. :w!는 덮어쓰기
  :!명령           선택한 항목을 로컬 명령의 표준 입력으로 넘김
  :tabs            다른 탭에 연결. 목록에서 /로 검색
  :clear           현재 로그 지우기
  :breakpoints off 중단점과 debugger 문을 모두 무시. on으로 다시 켬
  :catch on        처리하지 않은 예외에서 멈춤. all은 모든 예외, off는 끔
  :pause           지금 실행하는 JS에서 멈춤
  :rules           가로채기 규칙 목록
  :throttle 3g     느린 네트워크. offline, 3g, slow4g, 4g, off
  :device mobile   화면 크기. mobile, tablet, 800x600, off
  :shot 파일.png   보이는 화면을 그림으로 저장
  :q               종료";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    Normal,
    Insert,
    Command,
    Search,
    /// 스타일 선언 한 줄이나, 여러 줄 편집기.
    Edit,
}

pub enum Msg {
    /// `burst`는 붙여넣기로 들어온 키인지다.
    Key {
        key: KeyEvent,
        burst: bool,
    },
    Paste(String),
    Resize(u16, u16),
    /// 탭이 생기거나 바뀌거나 사라졌다.
    TabsChanged,
    /// 1초마다 온다. 보고 있는 패널을 새로 고친다.
    Tick,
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
    Styles {
        node: NodeId,
        matched: Value,
        box_model: Value,
    },
    Sources(Result<Vec<Resource>, String>),
    Storage(Vec<StorageRow>),
    Metrics {
        metrics: Value,
        vitals: Value,
    },
    Evaluated(Result<ConsoleEntry, String>),
    Body {
        serial: u64,
        result: Result<Body, String>,
    },
    Exported(Result<Exported, String>),
    /// 고치려고 받아 온 HTML.
    Html {
        node: NodeId,
        result: Result<String, String>,
    },
    Edited {
        edit: Edit,
        result: Result<(), String>,
    },
    /// `:!`로 실행한 명령의 출력.
    Piped(Result<String, String>),
    Tabs(Result<Vec<Target>, String>),
    TabsRefreshed(Vec<Target>),
    /// 열어 둔 내용을 다시 받은 결과.
    Refreshed {
        item: ExportItem,
        result: Result<String, String>,
    },
    /// 새로고침한 문서에서 찾은, 선택했던 요소.
    Restored(Option<NodeId>),
    /// 고치려고 받아 온 쿠키와 편집기에 띄울 내용.
    Cookie(Result<(Value, String), String>),
    /// Sources에 띄울 파일의 내용.
    Code {
        item: ExportItem,
        result: Result<String, String>,
    },
    Breakpoint(Result<Breakpoint, String>),
    /// 조용히 다시 건 중단점.
    Rebound(Vec<Breakpoint>),
    /// 받지 못했거나 읽을 수 없으면 `None`.
    Map {
        script: String,
        map: Option<Arc<SourceMap>>,
    },
    Properties {
        object: String,
        path: String,
        list: Vec<Property>,
    },
    /// 고치려고 받아 온 응답.
    Answer {
        url: String,
        result: Result<String, String>,
    },
    Completions {
        serial: u64,
        base: Option<String>,
        /// 페이지를 불러오는 중이라 받지 못했으면 `None`.
        names: Option<Vec<Name>>,
    },
    Failed(String),
    /// 알릴 내용만 있는 성공.
    Done(String),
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
    RemoteJson {
        object_id: String,
        fallback: String,
    },
    Body(String),
    /// `request`는 Chrome이 파일을 더 갖고 있지 않을 때 본문을 가져올 요청.
    Resource {
        resource: Resource,
        /// 지금 페이지에서 도는 스크립트.
        script: Option<String>,
        /// 고친 내용까지 들어 있는 스타일시트.
        sheet: Option<String>,
        request: Option<String>,
        /// Sources에서 고친 내용.
        edited: Option<String>,
    },
    /// 소스맵에 든 원본. 내용이 없으면 주소에서 받는다.
    Original {
        url: String,
        text: Option<Arc<str>>,
    },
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
    LoadStyles(NodeId),
    LoadSources,
    LoadStorage {
        origin: String,
    },
    DeleteStorage {
        origin: String,
        item: StorageItem,
    },
    SetStorage {
        origin: String,
        item: StorageItem,
    },
    LoadCookie(StorageItem),
    /// `text`를 쿠키로 저장한다. `old`는 고치기 전의 쿠키, `original`은 편집기에 띄웠던 내용.
    SetCookie {
        page: String,
        old: Value,
        original: String,
        text: String,
    },
    LoadHtml(NodeId),
    Edit(Edit),
    LoadMetrics,
    Reload {
        hard: bool,
    },
    Navigate(String),
    /// 사용자가 입력한 JS. `sh` 구문이 들어 있으면 로컬 명령을 실행하므로 Insert 제출로만 만든다.
    Eval {
        source: String,
        place: Place,
    },
    /// 자동 완성에 쓸 이름을 받는다. 부작용이 있는 식은 실행하지 않는다.
    Complete {
        serial: u64,
        base: Option<String>,
        place: Place,
    },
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
    RefreshTabs,
    Refresh(ExportItem),
    Restore {
        root: NodeId,
        selector: String,
    },
    Attach {
        target: Target,
        conn: u64,
    },
    LoadCode(ExportItem),
    SetBreakpoint(Breakpoint),
    /// 중단점을 모두 건 다음에 `resume`을 실행한다.
    Rebind {
        breakpoints: Vec<Breakpoint>,
        resume: Option<FrameNo>,
    },
    LoadMap {
        script: String,
        /// 스크립트와 소스맵의 주소.
        url: String,
        map: String,
    },
    /// 소스맵이 있는 스크립트를 실행하기 전에 멈추게 한다.
    WaitForMaps(bool),
    RemoveBreakpoint(String),
    EnableBreakpoints(bool),
    /// 예외에서 멈출지. `none`, `uncaught`, `all`.
    PauseOnExceptions(&'static str),
    Pause,
    Step {
        session: FrameNo,
        step: Step,
    },
    LoadProperties {
        object: String,
        path: String,
    },
    /// 이 주소들의 요청을 가로챈다. 비었으면 끈다.
    SetRules(Vec<String>),
    /// 가로챈 요청을 처리한다.
    Answer {
        id: String,
        verdict: Verdict,
    },
    /// 고칠 응답을 받아 온다.
    LoadAnswer(Box<RequestEntry>),
    Throttle(Option<Speed>),
    Emulate(Option<Device>),
    Screenshot {
        path: PathBuf,
        force: bool,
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
    pub styles: Vec<StyleLine>,
    /// CSS 변수를 접지 않은 전체. 스타일 화면에서 고칠 때 쓴다.
    pub styles_all: Vec<StyleLine>,
    pub styles_scroll: usize,
    pub sources: Vec<Resource>,
    pub storage: Vec<StorageRow>,
    pub metrics: Metrics,
    pub console_filter: usize,
    pub network_filter: usize,
    /// Elements는 `dom.selected`를, Console과 Network는 위치 대신 `Ring`의 번호를 쓴다.
    cursors: [usize; 6],
    offsets: [usize; 6],
    /// 맨 아래로 내려가면 새 항목을 따라가고, 위로 가거나 검색하면 멈춘다.
    following: [bool; 6],
    searches: [Option<SearchState>; 6],
    hits: Vec<NodeId>,
    /// DOM 검색을 기다리는 동안 문서가 바뀌었는지.
    search_is_stale: bool,
    highlighted: Option<NodeId>,
    /// 스타일을 요청한 요소. 바뀐 스타일을 다시 받으려면 비운다.
    styled: Option<NodeId>,
    styles_pending: bool,
    /// `styles`가 보여 주는 요소.
    styles_of: Option<NodeId>,
    positions: Positions,
    editing: Option<Session>,
    replaced: Option<NodePlace>,
    /// 고친 순서대로, 되돌릴 때 명령을 보낼 세션.
    undoable: Vec<FrameNo>,
    redoable: Vec<FrameNo>,
    pub debugger: Debugger,
    pub intercept: Interceptor,
    /// 콘솔에서 실행한 JS가 중단점에서 멈춰 있다. 그동안에도 콘솔을 쓸 수 있다.
    suspended: bool,
    pause_on: &'static str,
    speed: Option<Speed>,
    device: Option<Device>,
    /// 위에 덮인 화면을 닫으면 돌아갈 화면.
    under: Option<Popup>,
    live: Live,
    /// 방금 넣은 규칙의 선택자. 목록이 오면 그리로 간다.
    added_rule: Option<String>,
    document_url: String,
    /// 스타일시트 id와 URL.
    sheets: HashMap<String, String>,
    sources_stale: bool,
    panel_pending: bool,
    refreshed: Option<View>,
    /// 연결한 다음 열 주소. 연결한 뒤에 열어야 첫 요청부터 기록된다.
    pub start_url: Option<String>,
    quitting: bool,
    size: (u16, u16),
    keys: Keys,
    /// 콘솔, `:`, `/`에 입력한 것.
    histories: [Vec<String>; 3],
    history_at: usize,
    /// 이전 입력을 불러오기 전에 치던 글자.
    typed: String,
    completer: Completer,
    places: Places,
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
            styles: Vec::new(),
            styles_all: Vec::new(),
            styles_scroll: 0,
            sources: Vec::new(),
            storage: Vec::new(),
            metrics: Metrics::default(),
            console_filter: 0,
            network_filter: 0,
            cursors: [0; 6],
            offsets: [0; 6],
            following: [true; 6],
            searches: Default::default(),
            hits: Vec::new(),
            search_is_stale: false,
            highlighted: None,
            styled: None,
            styles_pending: false,
            styles_of: None,
            positions: Positions::default(),
            editing: None,
            replaced: None,
            undoable: Vec::new(),
            redoable: Vec::new(),
            debugger: Debugger::default(),
            intercept: Interceptor::default(),
            suspended: false,
            pause_on: "none",
            speed: None,
            device: None,
            under: None,
            live: Live::default(),
            added_rule: None,
            document_url: String::new(),
            sheets: HashMap::new(),
            sources_stale: true,
            panel_pending: false,
            refreshed: None,
            start_url: None,
            quitting: false,
            size: (80, 24),
            keys: Keys::default(),
            histories: Default::default(),
            history_at: 0,
            typed: String::new(),
            completer: Completer::default(),
            places: Places::default(),
            draft: String::new(),
        }
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        let tick = matches!(msg, Msg::Tick);
        let mut effects = match msg {
            Msg::Tick => vec![],
            Msg::Key { key, burst } => self.on_key(key, burst),
            Msg::Paste(text) => {
                self.on_paste(&text);
                self.keep_editor_top();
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
            Msg::TabsChanged => {
                self.live.tabs_changed();
                vec![]
            }
            Msg::Cdp { conn, event } if conn == self.conn => self.on_event(&event),
            Msg::Closed { conn, reason } if conn == self.conn => {
                self.target = None;
                self.highlighted = None;
                self.reset_debugger();
                self.intercept.held.clear();
                self.error(format!("{reason}. :tabs로 다른 탭에 연결하세요"));
                vec![]
            }
            Msg::Done { conn, outcome } if conn == self.conn => self.on_outcome(outcome),
            Msg::Cdp { .. } | Msg::Closed { .. } | Msg::Done { .. } => vec![],
        };
        self.sync_code();
        self.sync_live(tick, &mut effects);
        self.sync_highlight(&mut effects);
        self.sync_styles(&mut effects);
        self.refresh_panel(tick, &mut effects);
        effects
    }

    /// 새 탭에 연결한다. 이전 탭의 기록은 지운다.
    pub fn attach(&mut self, target: Target) -> Vec<Effect> {
        self.conn += 1;
        self.dom = DomTree::default();
        self.console.clear();
        self.network.clear();
        self.cursors = [0; 6];
        self.offsets = [0; 6];
        self.following = [true; 6];
        self.searches = Default::default();
        self.forget_edits();
        self.live = Live::default();
        self.document_url.clear();
        self.sources.clear();
        self.storage.clear();
        self.metrics = Metrics::default();
        self.sheets.clear();
        self.styles_pending = false;
        self.sources_stale = true;
        self.panel_pending = false;
        self.refreshed = None;
        self.reset_debugger();
        self.places = Places::default();
        self.completer = Completer::default();
        self.intercept.held.clear();
        self.popup = None;
        self.under = None;
        self.target = None;
        self.highlighted = None;
        self.notice(format!("연결하는 중: {}", target.url));
        let cancel = std::mem::take(&mut self.running).then_some(Effect::Cancel);
        cancel.into_iter().chain([Effect::Attach { target, conn: self.conn }]).collect()
    }

    /// 문서가 바뀌면 노드와 스타일의 위치, 브라우저의 되돌리기 기록이 모두 사라진다.
    fn forget_edits(&mut self) {
        self.styles.clear();
        self.styles_all.clear();
        self.styles_of = None;
        self.styled = None;
        self.positions = Positions::default();
        self.replaced = None;
        self.added_rule = None;
        self.undoable.clear();
        self.redoable.clear();
        self.under.take_if(|p| matches!(p, Popup::Styles { .. }));
        if matches!(self.popup, Some(Popup::Styles { .. })) {
            self.popup = None;
        }
        // 편집기에 쓴 내용은 남긴다. 선언 한 줄은 고칠 규칙이 사라졌다.
        if self.mode == Mode::Edit && self.view == View::Elements && !self.in_editor() {
            self.leave_prompt();
        }
    }

    pub fn cursor(&self) -> usize {
        self.cursor_of(self.view)
    }

    fn cursor_of(&self, view: View) -> usize {
        let last = self.len_of(view).saturating_sub(1);
        let saved = self.cursors[view as usize];
        match view {
            View::Elements => self.dom.row_of(self.dom.selected).unwrap_or(0),
            View::Console | View::Network => {
                let at = saved.saturating_sub(self.first_id(view));
                self.visible(view).partition_point(|n| *n < at).min(last)
            }
            _ => saved.min(last),
        }
    }

    fn select_row(&mut self, row: usize) {
        let v = self.view as usize;
        match self.view {
            View::Elements => self.dom.selected = self.dom.rows()[row].node,
            View::Console | View::Network => {
                self.cursors[v] = self.first_id(self.view) + self.visible(self.view)[row];
            }
            _ => self.cursors[v] = row,
        }
    }

    /// 필터를 통과한 로그나 요청의 `Ring` 위치.
    pub fn visible(&self, view: View) -> Vec<usize> {
        let (console, network) = (self.console.iter().enumerate(), self.network.entries().iter().enumerate());
        match view {
            View::Console => {
                console.filter(|(_, e)| e.matches(self.console_filter)).map(|(n, _)| n).collect()
            }
            View::Network => {
                network.filter(|(_, e)| e.matches(self.network_filter)).map(|(n, _)| n).collect()
            }
            _ => vec![],
        }
    }

    fn last_visible(&self, view: View) -> Option<usize> {
        match view {
            View::Console => (0..self.console.len())
                .rev()
                .find(|n| self.console.get(*n).unwrap().matches(self.console_filter)),
            _ => {
                let entries = self.network.entries();
                (0..entries.len()).rev().find(|n| entries.get(*n).unwrap().matches(self.network_filter))
            }
        }
    }

    fn first_id(&self, view: View) -> usize {
        if view == View::Console { self.console.first_id() } else { self.network.entries().first_id() }
    }

    fn selected_log(&self) -> Option<&ConsoleEntry> {
        self.console.get(*self.visible(View::Console).get(self.cursor_of(View::Console))?)
    }

    /// 화면 맨 위에 보일 행. 커서가 화면을 벗어난 만큼만 움직인다.
    pub fn offset(&self) -> usize {
        let (cursor, page) = (self.cursor(), self.page());
        let offset = self.offsets[self.view as usize].min(self.len().saturating_sub(page));
        offset.clamp((cursor + 1).saturating_sub(page), cursor)
    }

    /// 목록이나 상세 내용이 보이는 높이.
    pub fn page(&self) -> usize {
        usize::from(self.size.1.saturating_sub(2)).saturating_sub(self.bars()).max(1)
    }

    /// 목록 위에 붙는 필터 줄과 열 제목의 수.
    pub fn bars(&self) -> usize {
        match self.view {
            _ if self.popup.is_some() || self.size.1 < 10 => 0,
            View::Network => 2,
            View::Console => 1,
            _ => 0,
        }
    }

    /// 오른쪽 패널(스타일이나 디버거)의 폭. 좁은 화면에서는 보이지 않는다.
    pub fn pane_width(&self) -> Option<u16> {
        let styles = self.view == View::Elements && matches!(self.popup, None | Some(Popup::Styles { .. }));
        let shown = (styles || self.has_debug_pane()) && !self.in_editor() && self.size.0 >= 100;
        shown.then_some(self.size.0 * 2 / 5)
    }

    fn shows_styles(&self) -> bool {
        let pane = self.view == View::Elements && self.pane_width().is_some();
        pane || matches!(self.popup, Some(Popup::Styles { .. }))
    }

    pub fn search(&self) -> Option<&SearchState> {
        match &self.popup {
            Some(Popup::Request { pager, .. } | Popup::Output { pager }) => pager.search.as_ref(),
            Some(Popup::Tabs { search, .. } | Popup::Styles { search, .. }) => search.as_ref(),
            Some(Popup::Code(code)) => code.search.as_ref(),
            Some(Popup::Debug { .. } | Popup::Rules { .. } | Popup::Places { .. }) => None,
            None => self.searches[self.view as usize].as_ref(),
        }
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
            View::Console if self.console_filter == 0 => self.console.len(),
            View::Network if self.network_filter == 0 => self.network.entries().len(),
            View::Console | View::Network => self.visible(view).len(),
            View::Sources => self.sources.len(),
            View::Application => self.storage.len(),
            View::Performance => self.metrics.rows().len(),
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

    /// 화면에 보이는 요소의 스타일을 받아 둔다. 답이 올 때까지 다음 요청을 미뤄, 커서를 빠르게 옮겨도 밀리지 않는다.
    fn sync_styles(&mut self, effects: &mut Vec<Effect>) {
        let shown = self.shows_styles() && self.target.is_some();
        let wanted = if shown { self.dom.element_for(self.dom.selected) } else { None };
        if let Some(node) = wanted
            && wanted != self.styled
            && !self.styles_pending
        {
            self.styled = wanted;
            self.styles_pending = true;
            effects.push(Effect::LoadStyles(node));
        }
    }

    /// 패널에 들어왔을 때와 1초마다 데이터를 다시 받는다. 항목을 고르는 중에는 목록을 바꾸지 않는다.
    fn refresh_panel(&mut self, tick: bool, effects: &mut Vec<Effect>) {
        let entered = self.refreshed != Some(self.view);
        let busy = self.panel_pending
            || self.popup.is_some() && !self.live.shows_storage() && self.code().is_none()
            || self.keys.pending().is_some()
            || self.mode != Mode::Normal;
        let Some(target) = self.target.as_ref().filter(|_| !busy && (tick || entered)) else { return };
        let effect = match self.view {
            View::Sources if self.sources_stale => Effect::LoadSources,
            View::Application => Effect::LoadStorage { origin: origin(&target.url).into() },
            View::Performance => Effect::LoadMetrics,
            _ => {
                self.refreshed = Some(self.view);
                return;
            }
        };
        self.sources_stale &= self.view != View::Sources;
        self.refreshed = Some(self.view);
        self.panel_pending = true;
        effects.push(effect);
    }

    // --- 입력 ---

    fn on_key(&mut self, mut key: KeyEvent, burst: bool) -> Vec<Effect> {
        // Windows에서는 Ctrl-[가 Esc로 바뀌지 않고 그대로 온다.
        if key.code == KeyCode::Char('[') && key.modifiers == KeyModifiers::CONTROL {
            key = KeyEvent::from(KeyCode::Esc);
        }
        self.offsets[self.view as usize] = self.offset();
        if !burst {
            self.notice("");
        }
        let effects = match self.mode {
            Mode::Normal => match self.keys.feed(key) {
                Some(action) if burst && action.is_risky() => vec![],
                Some(action) => self.act(action),
                None => vec![],
            },
            Mode::Edit if self.in_editor() => self.edit_text(key, burst),
            Mode::Insert => self.type_js(key, burst),
            _ => self.edit(key, burst),
        };
        self.keep_editor_top();
        self.offsets[self.view as usize] = self.offset();
        effects
    }

    fn type_js(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        if let Some(effects) = self.choose_completion(key, burst) {
            return effects;
        }
        let mut effects = self.edit(key, burst);
        self.completer.shown = None;
        let typed = matches!(key.code, KeyCode::Char(_)) && !key.modifiers.contains(KeyModifiers::CONTROL);
        self.completer.retries = 0;
        if self.mode == Mode::Insert && !burst && (typed || key.code == KeyCode::Backspace) {
            effects.extend(self.suggest());
        }
        effects
    }

    fn on_paste(&mut self, text: &str) {
        self.completer.shown = None;
        if self.in_editor() {
            self.paste_in_editor(text);
        } else if self.mode != Mode::Normal {
            self.prompt.insert(text);
            if text.contains(['\n', '\r']) {
                self.warn_about_paste();
            }
        }
    }

    pub(super) fn warn_about_paste(&mut self) {
        self.notice("붙여넣은 줄바꿈은 실행하지 않습니다. 확인한 뒤 Enter를 누르세요");
    }

    fn edit(&mut self, key: KeyEvent, burst: bool) -> Vec<Effect> {
        let interrupt = key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL;
        if interrupt && self.running {
            return vec![Effect::Cancel];
        }
        let closes = matches!(self.mode, Mode::Command | Mode::Search);
        let erased = key.code == KeyCode::Backspace && self.prompt.text().is_empty() && closes;
        if interrupt || erased {
            self.leave_prompt();
            return vec![];
        }
        let side = key.modifiers == KeyModifiers::CONTROL;
        let older = key.code == KeyCode::Up || side && key.code == KeyCode::Char('p');
        let newer = key.code == KeyCode::Down || side && key.code == KeyCode::Char('n');
        if (older || newer) && self.history_slot().is_some() {
            self.recall(older);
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
            LineResult::Submit(text) => {
                if let Some(slot @ 1..) = self.history_slot() {
                    self.remember_input(slot, text.trim());
                }
                self.submit(text)
            }
        }
    }

    fn submit(&mut self, text: String) -> Vec<Effect> {
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Command => self.run_command(text.trim()),
            Mode::Search => self.start_search(text),
            Mode::Edit => self.submit_line(&text),
            mode => {
                self.mode = mode;
                self.evaluate(text)
            }
        }
    }

    /// 지금 입력하는 것을 남길 `histories`의 번호.
    fn history_slot(&self) -> Option<usize> {
        [Mode::Insert, Mode::Command, Mode::Search].iter().position(|m| *m == self.mode)
    }

    fn remember_input(&mut self, slot: usize, text: &str) {
        let history = &mut self.histories[slot];
        if !text.is_empty() && history.last().is_none_or(|last| last != text) {
            history.push(text.into());
        }
    }

    fn enter_prompt(&mut self, mode: Mode) {
        self.mode = mode;
        self.prompt.multiline = false;
        let text = if mode == Mode::Insert { std::mem::take(&mut self.draft) } else { String::new() };
        self.prompt.set(&text);
        self.history_at = self.history_slot().map_or(0, |n| self.histories[n].len());
        self.completer.forget();
    }

    fn leave_prompt(&mut self) {
        let text = self.prompt.take();
        if self.mode == Mode::Insert {
            self.draft = text;
        }
        self.editing = None;
        self.mode = Mode::Normal;
    }

    fn recall(&mut self, older: bool) {
        let Some(slot) = self.history_slot() else { return };
        let last = self.histories[slot].len();
        let at = if older { self.history_at.saturating_sub(1) } else { self.history_at + 1 }.min(last);
        if at == self.history_at {
            return;
        }
        if self.history_at == last {
            self.typed = self.prompt.take();
        }
        match self.histories[slot].get(at) {
            Some(text) => self.prompt.set(text),
            None => self.prompt.set(&std::mem::take(&mut self.typed)),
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
        let problem = problem.or_else(|| {
            self.lost_place()
                .then_some("고른 iframe이나 워커가 사라졌습니다. Enter를 누르면 페이지에서 실행합니다")
        });
        if let Some(problem) = problem {
            self.prompt.set(&source);
            self.error(problem);
            return vec![];
        }
        self.remember_input(0, &source);
        self.history_at = self.histories[0].len();
        self.draft.clear();
        // 필터가 켜져 있으면 결과가 보이지 않는다.
        self.console_filter = 0;
        self.following[View::Console as usize] = true;
        self.push_console(ConsoleEntry::new(Level::Input, source.trim_end()));
        self.running = true;
        vec![Effect::Eval { source, place: self.place() }]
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
            "tabs" => {
                if self.target.is_none() {
                    self.notice("탭을 찾는 중입니다. 브라우저가 물으면 허용을 누르세요");
                }
                return vec![Effect::ListTabs];
            }
            "reload" => return self.reload(false),
            "goto" if argument.trim().is_empty() => self.error("주소를 입력하세요. 예: :goto localhost:3000"),
            "goto" => return vec![Effect::Navigate(normalize_url(argument.trim()))],
            number if argument.is_empty() && number.parse::<usize>().is_ok() => {
                self.go_to_line(number.parse().unwrap_or(1));
            }
            "pause" => return vec![Effect::Pause],
            "breakpoints" | "catch" | "throttle" | "device" | "shot" | "shot!" => {
                return self.run_setting(name, argument.trim());
            }
            "rules" => return self.open_rules(),
            "help" => self.show_output(HELP.into()),
            "w" | "w!" if argument.trim().is_empty() => {
                self.error("파일 이름을 입력하세요. 예: :w page.html")
            }
            "w" | "w!" => {
                return self.export(Destination::File { path: argument.trim().into(), force: name == "w!" });
            }
            "clear" => {
                match self.view {
                    View::Console => self.console.clear(),
                    View::Network => self.network.clear(),
                    _ => return self.wrong_view(":clear", "Console과 Network"),
                }
                self.cursors[self.view as usize] = 0;
                self.following[self.view as usize] = true;
                self.searches[self.view as usize] = None;
                self.popup = None;
                self.under = None;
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
            self.notice("끝내려면 :q를 입력하거나 q를 두 번 누르세요");
            return vec![];
        }
        if self.popup.is_some() {
            return self.act_in_popup(action);
        }
        let half = (self.page() / 2).max(1) as isize;
        let quitting = std::mem::take(&mut self.quitting);
        match action {
            Action::Quit if quitting => return vec![Effect::Quit],
            Action::Quit => {
                self.quitting = true;
                self.notice("한 번 더 q를 누르면 종료합니다");
            }
            Action::PrevView => self.view = self.neighbor(View::ALL.len() - 1),
            Action::NextFilter => return self.cycle_filter(true),
            Action::PrevFilter => return self.cycle_filter(false),
            Action::Reload | Action::HardReload => return self.reload(action == Action::HardReload),
            Action::Styles => {
                return match self.view {
                    View::Sources => self.open_debug(),
                    View::Network => self.open_rules(),
                    View::Console => self.open_places(),
                    _ => self.open_styles(),
                };
            }
            Action::PaneDown if self.view == View::Sources => return self.step_code(Step::Over),
            Action::PaneDown => self.scroll_styles(3),
            Action::PaneUp => self.scroll_styles(-3),
            Action::Delete => return self.delete_item(),
            Action::Show(View::Sources) if self.debugger.paused().is_some() => {
                self.view = View::Sources;
                return self.open_call_frame();
            }
            Action::Show(view) => self.view = view,
            Action::NextView => {
                self.view = self.neighbor(1);
            }
            Action::Down => self.step(1),
            Action::Up => self.step(-1),
            Action::HalfDown => self.step(half),
            Action::HalfUp => self.step(-half),
            Action::PageDown => self.step(self.page() as isize),
            Action::PageUp => self.step(-(self.page() as isize)),
            Action::Center | Action::ToTop | Action::ToBottom => {
                let above = self.rows_above(action);
                self.offsets[self.view as usize] = self.cursor().saturating_sub(above);
            }
            Action::Top => self.step(isize::MIN),
            Action::Bottom => self.step(isize::MAX),
            Action::Left if self.view == View::Elements => self.fold(),
            Action::Right if self.view == View::Elements => return self.unfold(),
            Action::Open => return self.open(),
            Action::Insert => {
                self.view = View::Console;
                self.enter_prompt(Mode::Insert);
            }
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
            Action::Edit => return self.edit_item(),
            Action::Whole if self.view == View::Elements => {
                return self.view_item();
            }
            Action::Whole => return self.open(),
            Action::Continue | Action::StepOver | Action::StepInto | Action::StepOut => {
                return self.debug(action);
            }
            Action::Break | Action::Block if self.view == View::Network => return self.add_rule(action),
            Action::Break | Action::BreakIf if self.view == View::Sources => {
                self.error("Enter로 파일을 연 뒤 멈출 줄에서 누르세요");
            }
            Action::Break => return self.wrong_view("b", "Network와 Sources"),
            Action::BreakIf => return self.wrong_view("B", "Sources"),
            Action::Block => return self.wrong_view("x", "Network"),
            Action::Undo | Action::Redo if self.view != View::Elements => {
                return self.wrong_view("u와 Ctrl-r", "Elements");
            }
            Action::Undo => return self.history(true),
            Action::Redo => return self.history(false),
            Action::Add if self.view == View::Application => return self.add_item(),
            Action::Add | Action::Toggle | Action::Increase | Action::Decrease | Action::NewRule => {
                self.error("Elements에서 s를 눌러 연 스타일 화면에서 쓸 수 있습니다");
            }
            Action::Left | Action::Right | Action::Interrupt => {}
        }
        vec![]
    }

    fn debug(&mut self, action: Action) -> Vec<Effect> {
        let step = match action {
            Action::StepOver => Step::Over,
            Action::StepInto => Step::Into,
            Action::StepOut => Step::Out,
            _ => match self.continue_request() {
                Some(effects) => return effects,
                None => Step::Continue,
            },
        };
        self.step_code(step)
    }

    fn add_rule(&mut self, action: Action) -> Vec<Effect> {
        self.toggle_rule(if action == Action::Block { Reply::Block } else { Reply::Stop })
    }

    /// `zz`, `zt`, `zb`에서 커서 위에 보일 줄의 수.
    fn rows_above(&self, action: Action) -> usize {
        match action {
            Action::Center => self.page() / 2,
            Action::ToTop => 0,
            _ => self.page() - 1,
        }
    }

    /// `:120`. 코드와 상세 화면에서는 줄, 목록에서는 항목.
    fn go_to_line(&mut self, number: usize) {
        let (at, page) = (number.saturating_sub(1), self.page());
        match &mut self.popup {
            Some(Popup::Code(code)) => code.go(at, 0, page),
            Some(Popup::Request { pager, .. } | Popup::Output { pager }) => {
                pager.scroll = at;
                pager.scroll_by(0, page);
            }
            _ => {
                self.step(isize::MIN);
                self.step(at as isize);
            }
        }
    }

    fn neighbor(&self, distance: usize) -> View {
        View::ALL[(self.view as usize + distance) % View::ALL.len()]
    }

    fn cycle_filter(&mut self, forward: bool) -> Vec<Effect> {
        let (filter, count) = match self.view {
            View::Console => (&mut self.console_filter, console::FILTERS.len()),
            View::Network => (&mut self.network_filter, network::FILTERS.len()),
            _ => return self.wrong_view("f", "Console과 Network"),
        };
        *filter = (*filter + if forward { 1 } else { count - 1 }) % count;
        self.searches[self.view as usize] = None;
        if self.following[self.view as usize] && self.len() > 0 {
            self.select_row(self.len() - 1);
        }
        vec![]
    }

    fn reload(&mut self, hard: bool) -> Vec<Effect> {
        if self.target.is_none() {
            self.error("연결된 탭이 없습니다. :tabs로 탭을 고르세요");
            return vec![];
        }
        self.notice(if hard { "캐시 없이 새로고침합니다" } else { "새로고침합니다" });
        vec![Effect::Reload { hard }]
    }

    fn scroll_styles(&mut self, delta: isize) {
        let last = self.styles.len().saturating_sub(self.page());
        self.styles_scroll = self.styles_scroll.saturating_add_signed(delta).min(last);
    }

    fn delete_item(&mut self) -> Vec<Effect> {
        match self.view {
            View::Elements => return self.remove_node(),
            View::Network => return self.drop_request(),
            View::Sources => return self.restore_file(),
            _ => {}
        }
        let Some(target) = self.target.as_ref().filter(|_| self.view == View::Application) else {
            return self.wrong_view("dd", "Elements, Network, Sources, Application");
        };
        match self.storage.get(self.cursor()).cloned() {
            Some(StorageRow::Item(item)) => {
                let origin = origin(&target.url).into();
                self.notice(format!("지웠습니다: {}", item.key));
                vec![Effect::DeleteStorage { origin, item }]
            }
            _ => {
                self.error("지울 항목을 고르세요");
                vec![]
            }
        }
    }

    fn act_in_popup(&mut self, action: Action) -> Vec<Effect> {
        if let Some(Popup::Styles { cursor, .. }) = self.popup
            && let Some(effects) = self.act_in_styles(action, cursor)
        {
            return effects;
        }
        let taken = match self.popup {
            Some(Popup::Debug { cursor, .. }) => self.act_in_debug(action, cursor),
            Some(Popup::Rules { cursor, .. }) => self.act_in_rules(action, cursor),
            Some(Popup::Places { cursor }) => self.act_in_places(action, cursor),
            _ => None,
        };
        if let Some(effects) = taken {
            return effects;
        }
        let (in_code, in_request) =
            (matches!(self.popup, Some(Popup::Code(_))), matches!(self.popup, Some(Popup::Request { .. })));
        let page = self.page();
        let half = (page / 2).max(1) as isize;
        let delta = match action {
            Action::Down => 1,
            Action::Up => -1,
            Action::HalfDown => half,
            Action::HalfUp => -half,
            Action::PageDown => page as isize,
            Action::PageUp => -(page as isize),
            Action::Center | Action::ToTop | Action::ToBottom => {
                let above = self.rows_above(action);
                if let Some(Popup::Code(code)) = &mut self.popup {
                    code.top = code.cursor.saturating_sub(above);
                }
                return vec![];
            }
            Action::Top => isize::MIN,
            Action::Bottom => isize::MAX,
            Action::Quit | Action::Escape => {
                self.popup = self.under.take();
                return vec![];
            }
            Action::Help if matches!(self.popup, Some(Popup::Styles { .. })) => {
                self.show_output(HELP.into());
                return vec![];
            }
            Action::Show(_) | Action::NextView | Action::PrevView => {
                self.popup = None;
                self.under = None;
                return self.act(action);
            }
            Action::Command => {
                self.enter_prompt(Mode::Command);
                return vec![];
            }
            Action::Search => {
                self.enter_prompt(Mode::Search);
                return vec![];
            }
            Action::NextHit | Action::PrevHit => {
                self.jump(action == Action::NextHit);
                return vec![];
            }
            Action::Yank => return self.export(Destination::Clipboard),
            Action::YankCurl if in_request => return self.yank_curl(),
            Action::Continue | Action::StepOver | Action::StepInto | Action::StepOut => {
                return self.debug(action);
            }
            Action::PaneDown if self.view == View::Sources => return self.step_code(Step::Over),
            Action::Insert if self.debugger.paused().is_some() => {
                self.popup = None;
                self.under = None;
                return self.act(action);
            }
            Action::Reload | Action::HardReload if self.view == View::Sources => {
                return self.act_under(action);
            }
            Action::Styles if in_code => return self.open_debug(),
            Action::Edit if in_code => return self.edit_file(),
            Action::Break if in_code => return self.toggle_breakpoint(),
            Action::BreakIf if in_code => return self.edit_condition(),
            Action::Styles if in_request => return self.open_rules(),
            Action::Edit if in_request => return self.edit_request(),
            Action::Delete if in_request => return self.drop_request(),
            Action::Break | Action::Block if in_request => return self.add_rule(action),
            Action::Open => {
                return match self.popup.take() {
                    Some(Popup::Tabs { mut targets, cursor, .. }) => self.attach(targets.swap_remove(cursor)),
                    popup => {
                        self.popup = popup;
                        vec![]
                    }
                };
            }
            _ => return vec![],
        };
        match &mut self.popup {
            Some(Popup::Tabs { targets, cursor, .. }) => {
                *cursor = cursor.saturating_add_signed(delta).min(targets.len() - 1);
            }
            Some(Popup::Request { pager, .. } | Popup::Output { pager }) => pager.scroll_by(delta, page),
            Some(Popup::Styles { .. }) => self.move_in_styles(delta),
            Some(Popup::Code(code)) => code.step(delta, page),
            Some(Popup::Debug { cursor, .. }) => {
                *cursor =
                    cursor.saturating_add_signed(delta).min(self.debugger.rows().len().saturating_sub(1));
            }
            Some(Popup::Places { cursor }) => {
                *cursor = cursor.saturating_add_signed(delta);
                let last = self.spots().len() - 1;
                if let Some(Popup::Places { cursor }) = &mut self.popup {
                    *cursor = (*cursor).min(last);
                }
            }
            Some(Popup::Rules { cursor, top }) => {
                let last = self.intercept.rules.len().saturating_sub(1);
                *cursor = cursor.saturating_add_signed(delta).min(last);
                *top = (*top).clamp((*cursor + 1).saturating_sub(page), *cursor);
            }
            None => {}
        }
        vec![]
    }

    /// 열어 둔 화면을 그대로 두고 목록에서처럼 처리한다.
    fn act_under(&mut self, action: Action) -> Vec<Effect> {
        let popup = self.popup.take();
        let effects = self.act(action);
        self.popup = popup;
        effects
    }

    fn step(&mut self, delta: isize) {
        let Some(last) = self.len().checked_sub(1) else { return };
        let row = self.cursor().saturating_add_signed(delta).min(last);
        self.select_row(row);
        self.following[self.view as usize] = delta > 0 && row == last;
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
            Some((node, Fold::Closed)) => {
                let children = self.dom.expand(node).then_some(node);
                let document = self.dom.unloaded_document(node);
                return children.into_iter().chain(document).map(Effect::RequestChildren).collect();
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
                Some((_, Fold::Leaf)) => self.view_item(),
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
            View::Sources => match self.sources.get(self.cursor()).cloned() {
                Some(resource) => self.open_code(resource, None, false),
                None => vec![],
            },
            View::Application => {
                if let Some(StorageRow::Item(item)) = self.storage.get(self.cursor()) {
                    let item = item.clone();
                    self.show_output(pretty_json(&item.value).unwrap_or_else(|| item.value.clone()));
                    self.live.show(Some(Viewing::Storage(item)));
                }
                vec![]
            }
            View::Performance => vec![],
            View::Network => {
                let Some(serial) = self.selected_request().map(|r| r.serial) else { return vec![] };
                let pager = Pager::new(String::new(), 1);
                self.popup = Some(Popup::Request { serial, body: BodyState::Waiting, pager });
                self.refresh_request()
            }
        }
    }

    /// 선택한 항목의 전체 내용을 띄우고 바뀌는 대로 따라간다.
    fn view_item(&mut self) -> Vec<Effect> {
        let Ok(item) = self.current_item() else { return vec![] };
        self.live.opening = match &item {
            ExportItem::OuterHtml(node) => Some(Viewing::Node(*node)),
            _ => None,
        };
        vec![Effect::Export { item, to: Destination::Popup }]
    }

    fn show_output(&mut self, text: String) {
        self.live.show(None);
        if matches!(self.popup, Some(Popup::Styles { .. })) {
            self.under = self.popup.take();
        }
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
                self.select_row(hits[next]);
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
        let found = match &mut self.popup {
            Some(Popup::Request { pager, .. } | Popup::Output { pager }) => pager.find(query, forward, page),
            Some(Popup::Tabs { targets, cursor, search }) => {
                let wanted = query.to_lowercase();
                let matches = |t: &Target| {
                    format!("{} {} {}", t.title, t.url, readable_url(&t.url)).to_lowercase().contains(&wanted)
                };
                let hits: Vec<usize> = (0..targets.len()).filter(|n| matches(&targets[*n])).collect();
                let next = next_hit(&hits, Some(*cursor), forward);
                *cursor = next.map_or(*cursor, |n| hits[n]);
                *search =
                    next.map(|n| SearchState { query: query.into(), total: hits.len(), current: n + 1 });
                next.is_some()
            }
            Some(Popup::Styles { cursor, search, .. }) => {
                let wanted = query.to_lowercase();
                let matches =
                    |l: &StyleLine| format!("{} {}", l.text, l.source).to_lowercase().contains(&wanted);
                let lines = self.styles_all.iter().enumerate();
                let hits: Vec<usize> = lines.filter(|(_, l)| matches(l)).map(|(n, _)| n).collect();
                let next = next_hit(&hits, Some(*cursor), forward);
                *cursor = next.map_or(*cursor, |n| hits[n]);
                *search =
                    next.map(|n| SearchState { query: query.into(), total: hits.len(), current: n + 1 });
                next.is_some()
            }
            Some(Popup::Code(code)) => code.find(query, forward, page),
            Some(Popup::Debug { .. } | Popup::Rules { .. } | Popup::Places { .. }) | None => true,
        };
        self.keep_styles_top();
        if !found {
            self.error(format!("찾을 수 없습니다: {query}"));
        }
    }

    fn log_hits(&self, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        let request = |r: &RequestEntry| {
            let status = r.http_status.map(|s| s.to_string()).unwrap_or_default();
            format!("{} {status} {} {} {}", r.method, r.kind, r.url, readable_url(&r.url))
        };
        let visible = self.visible(self.view);
        let rows: Vec<String> = match self.view {
            View::Elements => vec![],
            View::Console => {
                let entries = visible.iter().filter_map(|n| self.console.get(*n));
                entries.map(|e| format!("{} {}", e.text, self.log_source(e))).collect()
            }
            View::Network => {
                visible.iter().filter_map(|n| self.network.entries().get(*n)).map(request).collect()
            }
            View::Sources => {
                self.sources.iter().map(|r| format!("{} {}", r.url, readable_url(&r.url))).collect()
            }
            View::Application => {
                let text = |row: &StorageRow| match row {
                    StorageRow::Header(area, _) => area.name().into(),
                    StorageRow::Item(i) => format!("{} {} {}", i.key, i.value, i.flags),
                };
                self.storage.iter().map(text).collect()
            }
            View::Performance => self.metrics.rows().iter().map(|r| r.name.into()).collect(),
        };
        let found = rows.iter().enumerate().filter(|(_, row)| row.to_lowercase().contains(&query));
        found.map(|(n, _)| n).collect()
    }

    // --- 내보내기 ---

    fn selected_request(&self) -> Option<&RequestEntry> {
        match &self.popup {
            Some(Popup::Request { serial, .. }) => self.network.find(*serial),
            _ => {
                let visible = self.visible(View::Network);
                self.network.entries().get(*visible.get(self.cursor_of(View::Network))?)
            }
        }
    }

    fn source_item(&self, resource: Resource) -> ExportItem {
        if resource.kind == "Source" {
            let text = self.debugger.original_text(&resource.url);
            return ExportItem::Original { url: resource.url, text };
        }
        let mut requests = self.network.entries().iter().rev();
        let request = requests.find(|r| r.url == resource.url && missing_body(r).is_none());
        // HTML 안의 `<style>`도 주소가 그 HTML이다.
        let mut sheets = self.sheets.iter().filter(|_| resource.kind == "Stylesheet");
        let sheet = sheets.find(|(_, url)| **url == resource.url).map(|(id, _)| id.clone());
        let request = request.map(|r| r.id.clone());
        let script = (resource.kind == "Script").then(|| self.debugger.script_for(&resource.url)).flatten();
        let edited = self.intercept.edited(&resource.url).map(String::from);
        ExportItem::Resource { resource, script, sheet, request, edited }
    }

    fn current_item(&self) -> Result<ExportItem, String> {
        let nothing = || "선택한 항목이 없습니다".to_string();
        match (&self.popup, self.view) {
            (Some(Popup::Tabs { .. }), _) => Err(nothing()),
            (Some(Popup::Styles { cursor, .. }), _) => {
                self.style_text(*cursor).map(ExportItem::Text).ok_or_else(nothing)
            }
            (Some(Popup::Code(code)), _) => Ok(ExportItem::Text(code.text.clone())),
            (Some(Popup::Debug { .. } | Popup::Rules { .. } | Popup::Places { .. }), _) => Err(nothing()),
            (Some(Popup::Output { pager }), _) => Ok(ExportItem::Text(pager.text.clone())),
            (Some(Popup::Request { .. }), _) | (None, View::Network) => {
                let request = self.selected_request().ok_or_else(nothing)?;
                if !request.messages.is_empty() {
                    let texts: Vec<_> = request.messages.iter().map(|m| m.text.as_str()).collect();
                    return Ok(ExportItem::Text(texts.join("\n")));
                }
                missing_body(request).map_or(Ok(ExportItem::Body(request.id.clone())), Err)
            }
            (None, View::Elements) => {
                let row = self.dom.rows().get(self.cursor()).ok_or_else(nothing)?;
                Ok(ExportItem::OuterHtml(row.node))
            }
            (None, View::Sources) => {
                Ok(self.source_item(self.sources.get(self.cursor()).ok_or_else(nothing)?.clone()))
            }
            (None, View::Application) => match self.storage.get(self.cursor()) {
                Some(StorageRow::Item(item)) => Ok(ExportItem::Text(item.value.clone())),
                _ => Err(nothing()),
            },
            (None, View::Performance) => {
                let rows = self.metrics.rows();
                let row = rows.get(self.cursor()).ok_or_else(nothing)?;
                Ok(ExportItem::Text(format!("{}: {}", row.name, row.value)))
            }
            (None, View::Console) => {
                let entry = self.selected_log().ok_or_else(nothing)?;
                let text = self.debugger.map_stack(&entry.text);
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
            self.offsets[v] = self.offsets[v].saturating_sub(1);
        }
        if follow && let Some(last) = self.last_visible(view) {
            self.cursors[v] = self.first_id(view) + last;
        }
    }

    fn push_console(&mut self, entry: ConsoleEntry) {
        let follow = self.follows(View::Console);
        let dropped = self.console.push(entry);
        self.after_push(View::Console, follow, dropped);
    }

    fn on_event(&mut self, event: &CdpEvent) -> Vec<Effect> {
        let CdpEvent { method, params } = event;
        if method != "DOM.setChildNodes" && method.starts_with("DOM.") {
            self.live.page_changed();
        }
        let session = params["session"].as_u64().unwrap_or_default();
        if method.starts_with("Page.frame") {
            self.on_place_event(method, params);
        }
        if matches!(method.as_str(), "DOM.frameDocument" | "DOM.frameGone") {
            // 문서와 함께 그 안의 되돌리기 기록도 사라진다.
            self.undoable.retain(|s| *s != session);
            self.redoable.retain(|s| *s != session);
            self.lose_edited_node_in(session);
            if method == "DOM.frameGone" {
                self.places.forget_session(session);
                self.forget_scripts(session);
            }
        }
        let main_frame = |id: &Value| self.target.as_ref().is_some_and(|t| *id == *t.id);
        match method.split_once('.').map_or("", |(domain, _)| domain) {
            "DOM" => match self.dom.apply(method, params) {
                DomChange::Reload => {
                    self.remember_selection();
                    self.dom.reset();
                    self.searches[View::Elements as usize] = None;
                    self.search_is_stale = true;
                    self.highlighted = None;
                    self.forget_edits();
                    self.lose_edited_node();
                    return vec![Effect::LoadDocument];
                }
                DomChange::StaleAttributes(ids) => {
                    if self.styled.is_some_and(|node| ids.contains(&node)) {
                        self.styled = None;
                    }
                    return vec![Effect::RefreshAttributes(ids)];
                }
                DomChange::Updated if params["nodeId"].as_i64() == self.styled => self.styled = None,
                DomChange::None | DomChange::Updated => {}
            },
            "Debugger" => return self.on_debugger(method, params),
            "Fetch" if method == "Fetch.requestPaused" => return self.on_request_paused(params),
            "Runtime" if method == "Runtime.executionContextsCleared" => {
                self.places.clear_contexts(session);
                self.forget_scripts(session);
                self.completer.forget();
            }
            "Target" => self.on_place_event(method, params),
            "Runtime" if method.starts_with("Runtime.executionContext") => {
                self.on_place_event(method, params)
            }
            "Log" if self.places.repeats(params) => {}
            "Network" => {
                self.sources_stale |= method == "Network.loadingFinished";
                if method == "Network.loadingFailed" {
                    // 페이지가 떠나면서 취소한 요청은 더 기다리지 않는다.
                    self.intercept.held.retain(|h| params["requestId"] != *h.request);
                }
                let follow = self.follows(View::Network);
                let dropped = self.network.apply(method, params);
                self.after_push(View::Network, follow, dropped);
                if let Some(Popup::Request { serial, .. }) = self.popup
                    && self.network.find(serial).is_some_and(|r| params["requestId"] == *r.id)
                {
                    return self.refresh_request();
                }
            }
            "CSS" => match method.as_str() {
                "CSS.styleSheetAdded" => {
                    let header = &params["header"];
                    if let (Some(id), Some(url)) =
                        (header["styleSheetId"].as_str(), header["sourceURL"].as_str())
                    {
                        let url = if header["origin"] == "inspector" { "vdev에서 추가" } else { url };
                        self.sheets.insert(id.into(), url.into());
                        self.sources_stale |= url.contains("://");
                    }
                }
                "CSS.styleSheetRemoved" => {
                    self.sheets.remove(params["styleSheetId"].as_str().unwrap_or_default());
                    self.styled = None;
                }
                "CSS.styleSheetChanged" | "CSS.mediaQueryResultChanged" => {
                    self.styled = None;
                    self.live.content_changed();
                }
                _ => {}
            },
            _ if method == "Page.javascriptDialogOpening" => {
                let message = params["message"].as_str().unwrap_or_default();
                self.error(format!("페이지가 창을 띄우고 멈췄습니다. 브라우저에서 닫으세요: {message}"));
            }
            _ if method == "Page.javascriptDialogClosed" => self.notice(""),
            "Page" => {
                if matches!(method.as_str(), "Page.loadEventFired" | "Page.frameNavigated") {
                    self.sources_stale = true;
                    self.live.content_changed();
                }
                // 이전 문서의 스타일시트는 지워졌다고 알려 주지 않는다.
                if method == "Page.frameNavigated" {
                    if params["frame"]["parentId"].is_null() {
                        self.sheets.clear();
                    } else if self.dom.is_outside(params["frame"]["id"].as_str().unwrap_or_default()) {
                        self.sheets.retain(|id, _| split_tag(id).0 != session);
                    }
                }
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
                let mut effects = vec![Effect::LoadDocument];
                effects.extend(self.restore_settings());
                effects.extend(self.start_url.take().map(Effect::Navigate));
                return effects;
            }
            Outcome::AttachFailed(error) => self.error(format!("{error}. :tabs로 다시 고르세요")),
            Outcome::Document(Ok(document)) => {
                self.dom.load(&document["root"]);
                self.document_url = document["root"]["documentURL"].as_str().unwrap_or_default().into();
                self.highlighted = None;
                return self.restore().into_iter().collect();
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
            Outcome::Styles { node, matched, box_model } => {
                self.styles_pending = false;
                if Some(node) == self.dom.element_for(self.dom.selected) {
                    let lines = |brief| style_lines(&matched, &box_model, &self.sheets, brief);
                    self.set_styles(node, lines(true), lines(false));
                }
            }
            Outcome::Sources(result) => {
                self.panel_pending = false;
                match result {
                    Ok(sources) => {
                        let v = View::Sources as usize;
                        let url = self.sources.get(self.cursors[v]).map(|r| r.url.clone());
                        self.sources = self.debugger.add_scripts(sources);
                        let at = self.sources.iter().position(|r| Some(&r.url) == url.as_ref());
                        self.cursors[v] = at.unwrap_or(0);
                    }
                    Err(error) => self.error(error),
                }
            }
            Outcome::Storage(rows) => {
                self.panel_pending = false;
                let v = View::Application as usize;
                let same = |a: &StorageRow, b: &StorageRow| match (a, b) {
                    (StorageRow::Header(a, _), StorageRow::Header(b, _)) => a == b,
                    (StorageRow::Item(a), StorageRow::Item(b)) => {
                        (a.area, &a.key, &a.scope) == (b.area, &b.key, &b.scope)
                    }
                    _ => false,
                };
                if let Some(old) = self.storage.get(self.cursors[v])
                    && let Some(at) = rows.iter().position(|r| same(r, old))
                {
                    self.cursors[v] = at;
                }
                self.storage = rows;
                self.follow_storage_value();
            }
            Outcome::Metrics { metrics, vitals } => {
                self.panel_pending = false;
                self.metrics.push(&metrics, vitals);
            }
            Outcome::Evaluated(result) => {
                if std::mem::take(&mut self.running) || std::mem::take(&mut self.suspended) {
                    self.push_console(result.unwrap_or_else(|error| ConsoleEntry::new(Level::Error, error)));
                    // 콘솔에서 변수를 바꿨을 수 있다.
                    self.completer.forget();
                    return self.load_variables();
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
            Outcome::Exported(Ok(Exported::Output(text))) => {
                let viewing = self.live.opening.take();
                self.show_output(text);
                self.live.show(viewing);
            }
            Outcome::Done(text) => self.notice(text),
            Outcome::Refreshed { item, result } => self.on_refreshed(item, result),
            Outcome::Restored(node) => self.on_restored(node),
            Outcome::TabsRefreshed(targets) => self.on_tabs_refreshed(targets),
            Outcome::Cookie(Ok((old, text))) => self.open_cookie(old, text),
            Outcome::Code { item, result } => return self.on_code(item, result),
            Outcome::Breakpoint(result) => return self.on_breakpoint(result),
            Outcome::Rebound(list) => return self.on_rebound(list),
            Outcome::Map { script, map } => return self.on_map(&script, map),
            Outcome::Properties { object, path, list } => return self.on_properties(&object, &path, list),
            Outcome::Completions { serial, base, names } => return self.on_completions(serial, base, names),
            Outcome::Answer { url, result } => self.open_answer(url, result),
            Outcome::Html { node, result: Ok(html) } => self.open_html(node, html),
            Outcome::Edited { edit, result } => return self.on_edited(edit, result),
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
                self.popup = Some(Popup::Tabs { targets, cursor, search: None });
                self.live.tabs_listed();
                self.notice("");
            }
            Outcome::Document(Err(error))
            | Outcome::Hits { result: Err(error), .. }
            | Outcome::Html { result: Err(error), .. }
            | Outcome::Cookie(Err(error))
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
