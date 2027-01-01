//! JS 디버거. 중단점, 멈춘 자리, 호출 스택, 변수.

use std::collections::HashSet;

use super::code::Code;
use super::console::format_value;
use super::edit::Editing;
use super::*;
use crate::cdp::tab::{FrameNo, split_tag};

/// 변수 하나를 펼쳤을 때 보여 줄 속성의 수.
const MAX_PROPERTIES: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Continue,
    Over,
    Into,
    Out,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Breakpoint {
    pub id: String,
    pub url: String,
    pub line: usize,
    pub column: usize,
    pub condition: String,
    /// 그 줄의 코드가 페이지에 있는지. 아직 불러오지 않은 파일이면 불러올 때 걸린다.
    pub bound: bool,
}

struct Script {
    url: String,
    /// HTML 안에 든 스크립트. 줄 번호를 문서의 처음부터 센다.
    inline: bool,
    order: usize,
}

#[derive(Clone, Debug)]
pub struct CallFrame {
    pub id: String,
    pub name: String,
    pub script: String,
    pub line: usize,
    pub column: usize,
    roots: Vec<Property>,
}

pub struct Paused {
    session: FrameNo,
    pub frames: Vec<CallFrame>,
    pub at: usize,
    pub reason: String,
    /// 한 단계 실행하는 중. 곧 다시 멈추므로 잠시 그대로 보여 준다.
    moving: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Property {
    pub name: String,
    pub value: String,
    pub object: Option<String>,
}

pub struct Variable {
    pub depth: usize,
    path: String,
    pub property: Property,
    pub open: bool,
}

pub enum DebugRow {
    Title(String),
    Frame(usize),
    Variable(usize),
    Breakpoint(usize),
}

#[derive(Default)]
pub struct Debugger {
    scripts: HashMap<String, Script>,
    parsed: usize,
    pub breakpoints: Vec<Breakpoint>,
    /// iframe은 따로 멈출 수 있다. 마지막에 멈춘 것을 보여 준다.
    paused: Vec<Paused>,
    pub variables: Vec<Variable>,
    /// 펼쳐 둔 변수. 한 단계 실행해도 다시 펼친다.
    opened: HashSet<String>,
    /// 중단점을 잠시 모두 끔.
    pub off: bool,
    /// 내용을 기다리는 파일.
    opening: Option<Opening>,
}

struct Opening {
    item: ExportItem,
    url: String,
    script: bool,
    at: Option<(usize, usize)>,
    edit: bool,
}

impl Debugger {
    pub fn paused(&self) -> Option<&Paused> {
        self.paused.last()
    }

    fn url_of(&self, script: &str) -> &str {
        self.scripts.get(script).map_or("", |s| &s.url)
    }

    /// `url`에서 마지막으로 읽은 스크립트.
    pub(super) fn script_for(&self, url: &str) -> Option<String> {
        let found = self.scripts.iter().filter(|(_, s)| s.url == url && !s.inline);
        found.max_by_key(|(_, s)| s.order).map(|(id, _)| id.clone())
    }

    /// 프로그램이 멈춰 있는 파일과 줄. `app.js:12`.
    pub fn place(&self, frame: &CallFrame) -> String {
        let url = self.url_of(&frame.script);
        let name = url.split(['?', '#']).next().unwrap_or_default().rsplit('/').find(|s| !s.is_empty());
        let (_, id) = split_tag(&frame.script);
        format!("{}:{}", name.map_or(format!("VM{id}"), readable_url), frame.line + 1)
    }

    pub fn rows(&self) -> Vec<DebugRow> {
        let mut rows = Vec::new();
        if let Some(paused) = self.paused() {
            rows.push(DebugRow::Title(format!("멈춤: {}", paused.reason)));
            rows.extend((0..paused.frames.len()).map(DebugRow::Frame));
            rows.push(DebugRow::Title("변수".into()));
            rows.extend((0..self.variables.len()).map(DebugRow::Variable));
        }
        if !self.breakpoints.is_empty() {
            rows.push(DebugRow::Title(if self.off { "중단점 (모두 꺼 둠)" } else { "중단점" }.into()));
            rows.extend((0..self.breakpoints.len()).map(DebugRow::Breakpoint));
        }
        rows
    }

    fn forget_scripts(&mut self, session: FrameNo) {
        self.scripts.retain(|id, _| split_tag(id).0 != session);
    }
}

/// `Runtime.getProperties` 응답에서 보여 줄 속성.
pub fn properties(reply: &Value) -> Vec<Property> {
    let list = reply["result"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut all: Vec<Property> = list.iter().filter(|p| p["symbol"].is_null()).map(property).collect();
    if all.len() > MAX_PROPERTIES {
        let more = format!("{}개 더 있음", all.len() - MAX_PROPERTIES);
        all.truncate(MAX_PROPERTIES);
        all.push(Property { name: "…".into(), value: more, object: None });
    }
    all
}

fn property(json: &Value) -> Property {
    let value = &json["value"];
    let text = match (value.is_object(), json["get"].is_object()) {
        (true, _) => format_value(value),
        (_, true) => "(...)".into(),
        _ => "(아직 값이 없음)".into(),
    };
    let text = if value["type"] == "string" { format!("{text:?}") } else { text };
    let object = value["objectId"].as_str().filter(|_| value["type"] != "symbol").map(String::from);
    Property { name: json["name"].as_str().unwrap_or_default().into(), value: text, object }
}

fn call_frame(json: &Value) -> CallFrame {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let number = |v: &Value| v.as_u64().unwrap_or_default() as usize;
    let mut roots = Vec::new();
    for key in ["returnValue", "this"] {
        let name = if key == "this" { "this" } else { "반환값" };
        if json[key].is_object() && json[key]["type"] != "undefined" {
            roots.push(property(&serde_json::json!({ "name": name, "value": json[key] })));
        }
    }
    for scope in json["scopeChain"].as_array().into_iter().flatten() {
        let name = match scope["type"].as_str().unwrap_or_default() {
            "local" => "Local",
            "block" => "Block",
            "closure" => "Closure",
            "catch" => "Catch",
            "script" => "Script",
            "module" => "Module",
            "global" => "Global",
            other => other,
        };
        let owner = scope["name"].as_str().unwrap_or_default().to_string();
        let object = scope["object"]["objectId"].as_str().map(String::from);
        roots.push(Property { name: name.into(), value: owner, object });
    }
    let name = text(&json["functionName"]);
    CallFrame {
        id: text(&json["callFrameId"]),
        name: if name.is_empty() { "(익명)".into() } else { name },
        script: text(&json["location"]["scriptId"]),
        line: number(&json["location"]["lineNumber"]),
        column: number(&json["location"]["columnNumber"]),
        roots,
    }
}

fn reason(params: &Value) -> String {
    let data = &params["data"];
    let hit = params["hitBreakpoints"].as_array().is_some_and(|b| !b.is_empty());
    match params["reason"].as_str().unwrap_or_default() {
        _ if hit => "중단점".into(),
        "exception" | "promiseRejection" => {
            let text = data["description"].as_str().map_or_else(|| data["value"].to_string(), String::from);
            format!("예외 {}", text.lines().next().unwrap_or_default())
        }
        "OOM" => "메모리 부족".into(),
        "assert" => "assert 실패".into(),
        _ => "debugger 문이나 한 단계 실행".into(),
    }
}

impl App {
    /// 오른쪽에 디버거 패널을 보여 줄지.
    pub(super) fn has_debug_pane(&self) -> bool {
        let popup = matches!(self.popup, None | Some(Popup::Code(_) | Popup::Debug { .. }));
        let busy = self.debugger.paused().is_some() || !self.debugger.breakpoints.is_empty();
        self.view == View::Sources && popup && busy
    }

    /// 보이는 코드 화면. 디버거 패널을 고르는 동안에는 뒤에 깔려 있다.
    pub fn code(&self) -> Option<&Code> {
        match (&self.popup, &self.under) {
            (Some(Popup::Code(code)), _) | (Some(Popup::Debug { .. }), Some(Popup::Code(code))) => Some(code),
            _ => None,
        }
    }

    pub(super) fn code_mut(&mut self) -> Option<&mut Code> {
        match (&mut self.popup, &mut self.under) {
            (Some(Popup::Code(code)), _) | (Some(Popup::Debug { .. }), Some(Popup::Code(code))) => Some(code),
            _ => None,
        }
    }

    /// 고른 호출 스택이 `code`에 있으면 그 줄과 열.
    pub fn paused_in(&self, code: &Code) -> Option<(usize, usize)> {
        let paused = self.debugger.paused()?;
        let frame = paused.frames.get(paused.at)?;
        let same = match &code.item {
            ExportItem::Resource { script: Some(script), .. } => *script == frame.script,
            _ => !code.url.is_empty() && self.debugger.url_of(&frame.script) == code.url,
        };
        same.then_some((frame.line, frame.column))
    }

    pub(super) fn code_width(&self) -> usize {
        usize::from(self.size.0 - self.pane_width().unwrap_or(0)).saturating_sub(2)
    }

    /// 창이나 패널의 크기가 바뀌었으면 코드를 다시 나눈다.
    pub(super) fn sync_code(&mut self) {
        let (width, page) = (self.code_width(), self.page());
        if let Some(code) = self.code_mut() {
            code.layout(width);
            code.keep_top(page);
        }
        let rows = self.debugger.rows().len();
        if rows == 0 && matches!(self.popup, Some(Popup::Debug { .. })) {
            self.popup = self.under.take();
        }
        let last = rows.saturating_sub(1);
        if let Some(Popup::Debug { cursor, top }) = &mut self.popup {
            *cursor = (*cursor).min(last);
            *top = (*top).clamp((*cursor + 1).saturating_sub(page), *cursor);
        }
    }

    // --- 브라우저에서 온 이벤트 ---

    pub(super) fn on_debugger(&mut self, method: &str, params: &Value) -> Vec<Effect> {
        let session = params["session"].as_u64().unwrap_or_default();
        match method {
            "Debugger.scriptParsed" => {
                let text = |key: &str| params[key].as_str().unwrap_or_default().to_string();
                let inline = params["startLine"] != 0 || params["startColumn"] != 0;
                self.debugger.parsed += 1;
                let script = Script { url: text("url"), inline, order: self.debugger.parsed };
                self.debugger.scripts.insert(text("scriptId"), script);
            }
            "Debugger.breakpointResolved" => {
                let id = params["breakpointId"].as_str().unwrap_or_default();
                let place = &params["location"];
                if let Some(found) = self.debugger.breakpoints.iter_mut().find(|b| b.id == id) {
                    found.bound = true;
                    found.line = place["lineNumber"].as_u64().unwrap_or_default() as usize;
                    found.column = place["columnNumber"].as_u64().unwrap_or_default() as usize;
                }
            }
            "Debugger.paused" => {
                let frames = params["callFrames"].as_array().into_iter().flatten().map(call_frame).collect();
                self.debugger.paused.retain(|p| p.session != session);
                let paused = Paused { session, frames, at: 0, reason: reason(params), moving: false };
                self.debugger.paused.push(paused);
                // 콘솔에서 부른 함수가 멈췄으면, 멈춘 동안 콘솔을 다시 쓸 수 있게 한다.
                self.suspended |= std::mem::take(&mut self.running);
                return self.show_pause();
            }
            "Debugger.resumed" => {
                self.debugger.paused.retain(|p| p.session != session || p.moving);
                if self.debugger.paused().is_none_or(|p| !p.moving) {
                    return self.load_variables();
                }
            }
            _ => {}
        }
        vec![]
    }

    /// 문서가 바뀌면 `resumed` 없이 풀린다.
    pub(super) fn forget_scripts(&mut self, session: FrameNo) {
        self.debugger.forget_scripts(session);
        self.debugger.paused.retain(|p| p.session != session);
        if self.debugger.paused.is_empty() {
            self.debugger.variables.clear();
        }
    }

    /// 한 단계 실행했는데 1초 안에 멈추지 않으면 계속 실행되는 것이다.
    pub(super) fn settle_steps(&mut self) {
        let before = self.debugger.paused.len();
        self.debugger.paused.retain_mut(|p| !p.moving);
        if self.debugger.paused.len() < before {
            self.debugger.variables.clear();
        }
    }

    fn show_pause(&mut self) -> Vec<Effect> {
        let mut effects = self.load_variables();
        let Some(frame) = self.debugger.paused().and_then(|p| p.frames.first()) else { return effects };
        let place = self.debugger.place(frame);
        // 무언가 입력하는 중이면 화면을 빼앗지 않는다.
        let typing = self.mode != Mode::Normal && !(self.suspended && self.prompt.text().is_empty());
        if typing {
            self.error(format!("{place}에서 멈췄습니다. 입력을 마치고 4를 누르면 보입니다"));
            return effects;
        }
        if self.mode != Mode::Normal {
            self.leave_prompt();
        }
        self.view = View::Sources;
        self.notice("");
        effects.extend(self.open_call_frame());
        effects
    }

    // --- 멈춘 자리 ---

    /// 고른 호출 스택의 코드를 연다.
    pub(super) fn open_call_frame(&mut self) -> Vec<Effect> {
        let Some(paused) = self.debugger.paused() else { return vec![] };
        let Some(frame) = paused.frames.get(paused.at).cloned() else { return vec![] };
        let at = Some((frame.line, frame.column));
        let script = self.debugger.scripts.get(&frame.script);
        let (url, inline) = script.map_or((String::new(), false), |s| (s.url.clone(), s.inline));
        let resource = Resource { frame: String::new(), url, kind: "Script".into(), size: 0 };
        if inline {
            let known = self.sources.iter().find(|r| r.url == resource.url).cloned();
            let owner = self.target.as_ref().map(|t| t.id.clone()).unwrap_or_default();
            let document = Resource { frame: owner, kind: "Document".into(), ..resource };
            return self.open_code(known.unwrap_or(document), at, false);
        }
        let item = ExportItem::Resource {
            resource: resource.clone(),
            script: Some(frame.script),
            sheet: None,
            request: None,
            edited: None,
        };
        self.open_item(Opening { item, url: resource.url, script: true, at, edit: false })
    }

    pub(super) fn open_code(
        &mut self,
        resource: Resource,
        at: Option<(usize, usize)>,
        edit: bool,
    ) -> Vec<Effect> {
        let (url, script) = (resource.url.clone(), resource.kind != "Stylesheet");
        let item = self.source_item(resource);
        self.open_item(Opening { item, url, script, at, edit })
    }

    fn open_item(&mut self, opening: Opening) -> Vec<Effect> {
        let page = self.page();
        // 목록에서 연 파일에서 멈췄으면 그 화면을 그대로 쓴다.
        let running = |item: &ExportItem| match item {
            ExportItem::Resource { script, edited: None, .. } => script.clone(),
            _ => None,
        };
        if let Some(code) = self.code_mut()
            && (code.item == opening.item
                || running(&code.item).is_some() && running(&code.item) == running(&opening.item))
            && !opening.edit
        {
            if let Some((line, column)) = opening.at {
                code.go(line, column, page);
            }
            return vec![];
        }
        let item = opening.item.clone();
        self.debugger.opening = Some(opening);
        vec![Effect::LoadCode(item)]
    }

    pub(super) fn on_code(&mut self, item: ExportItem, result: Result<String, String>) -> Vec<Effect> {
        let Some(opening) = self.debugger.opening.take_if(|o| o.item == item) else { return vec![] };
        if self.view != View::Sources || self.mode != Mode::Normal {
            return vec![];
        }
        let text = match result {
            Ok(text) => text,
            Err(error) => {
                self.error(error);
                return vec![];
            }
        };
        let (width, page) = (self.code_width(), self.page());
        let Opening { url, script, at, edit, .. } = opening;
        let viewing = match &item {
            ExportItem::Resource { resource, .. } if !resource.frame.is_empty() => {
                Some(Viewing::Source(resource.clone()))
            }
            _ => None,
        };
        let mut code = Code::new(item, url, script, text, width);
        if let Some((line, column)) = at {
            code.go(line, column, page);
        }
        self.live.show(viewing);
        if matches!(self.popup, Some(Popup::Debug { .. })) {
            self.under = Some(Popup::Code(Box::new(code)));
        } else {
            self.under = None;
            self.popup = Some(Popup::Code(Box::new(code)));
        }
        if edit { self.edit_file() } else { vec![] }
    }

    pub(super) fn step_code(&mut self, step: Step) -> Vec<Effect> {
        let Some(paused) = self.debugger.paused.last_mut() else {
            self.error("멈춰 있지 않습니다. Sources에서 b로 중단점을 거세요");
            return vec![];
        };
        if paused.moving {
            return vec![];
        }
        let session = paused.session;
        paused.moving = step != Step::Continue;
        vec![Effect::Step { session, step }]
    }

    // --- 변수 ---

    /// 고른 호출 스택의 변수를 처음부터 받는다.
    pub(super) fn load_variables(&mut self) -> Vec<Effect> {
        let debugger = &mut self.debugger;
        debugger.variables.clear();
        let Some(frame) = debugger.paused.last().and_then(|p| p.frames.get(p.at)) else { return vec![] };
        if debugger.opened.is_empty() {
            debugger.opened.extend(["Local".into(), "Block".into()]);
        }
        let roots = frame.roots.clone();
        self.insert_variables(0, 0, "", roots)
    }

    fn insert_variables(&mut self, at: usize, depth: usize, path: &str, list: Vec<Property>) -> Vec<Effect> {
        let mut effects = Vec::new();
        let new = list.into_iter().map(|property| {
            let path =
                if path.is_empty() { property.name.clone() } else { format!("{path}/{}", property.name) };
            let open = property.object.is_some() && self.debugger.opened.contains(&path);
            if let Some(object) = property.object.clone().filter(|_| open) {
                effects.push(Effect::LoadProperties { object, path: path.clone() });
            }
            Variable { depth, path, property, open }
        });
        let new: Vec<_> = new.collect();
        self.debugger.variables.splice(at..at, new);
        effects
    }

    pub(super) fn on_properties(&mut self, object: &str, path: &str, list: Vec<Property>) -> Vec<Effect> {
        let same = |v: &Variable| v.path == path && v.open && v.property.object.as_deref() == Some(object);
        let Some(at) = self.debugger.variables.iter().position(same) else { return vec![] };
        let depth = self.debugger.variables[at].depth + 1;
        if self.debugger.variables.get(at + 1).is_some_and(|v| v.depth >= depth) {
            return vec![];
        }
        self.insert_variables(at + 1, depth, path, list)
    }

    fn toggle_variable(&mut self, at: usize) -> Vec<Effect> {
        let variable = &mut self.debugger.variables[at];
        let Some(object) = variable.property.object.clone() else { return vec![] };
        let (path, depth) = (variable.path.clone(), variable.depth);
        variable.open = !variable.open;
        if variable.open {
            self.debugger.opened.insert(path.clone());
            return vec![Effect::LoadProperties { object, path }];
        }
        self.debugger.opened.remove(&path);
        let inside = self.debugger.variables[at + 1..].iter().take_while(|v| v.depth > depth).count();
        self.debugger.variables.drain(at + 1..at + 1 + inside);
        vec![]
    }

    // --- 디버거 패널 ---

    pub(super) fn open_debug(&mut self) -> Vec<Effect> {
        if self.debugger.rows().is_empty() {
            self.error("멈춘 곳도 중단점도 없습니다. 파일을 열고 b로 중단점을 거세요");
            return vec![];
        }
        self.under = self.popup.take();
        self.popup = Some(Popup::Debug { cursor: 1, top: 0 });
        vec![]
    }

    pub(super) fn act_in_debug(&mut self, action: Action, cursor: usize) -> Option<Vec<Effect>> {
        let rows = self.debugger.rows();
        let row = rows.get(cursor)?;
        // 패널과 코드가 나란히 보이지 않으면 코드로 넘어간다.
        let jumps = matches!(row, DebugRow::Frame(_) | DebugRow::Breakpoint(_));
        if action == Action::Open && jumps && self.pane_width().is_none() {
            self.popup = self.under.take();
        }
        match (action, row) {
            (Action::Styles, _) => self.popup = self.under.take(),
            (Action::Open | Action::Left | Action::Right, DebugRow::Variable(n)) => {
                let open = self.debugger.variables[*n].open;
                if action == Action::Open || open == (action == Action::Left) {
                    return Some(self.toggle_variable(*n));
                }
            }
            (Action::Open, DebugRow::Frame(n)) => {
                self.debugger.paused.last_mut()?.at = *n;
                let mut effects = self.load_variables();
                effects.extend(self.open_call_frame());
                return Some(effects);
            }
            (Action::Open, DebugRow::Breakpoint(n)) => {
                let Breakpoint { url, line, column, .. } = self.debugger.breakpoints[*n].clone();
                let known = self.sources.iter().find(|r| r.url == url).cloned();
                let resource =
                    known.unwrap_or(Resource { frame: String::new(), url, kind: "Script".into(), size: 0 });
                return Some(self.open_code(resource, Some((line, column)), false));
            }
            (Action::Delete | Action::Break, DebugRow::Breakpoint(n)) => {
                return Some(self.remove_breakpoint(*n));
            }
            (Action::Yank, DebugRow::Variable(n)) => {
                let Property { name, value, object } = self.debugger.variables[*n].property.clone();
                return Some(copy(match object {
                    Some(object_id) => ExportItem::RemoteJson { object_id, fallback: value },
                    None if value.is_empty() => ExportItem::Text(name),
                    None => ExportItem::Text(value),
                }));
            }
            (Action::Yank, _) => {
                self.error("복사할 변수를 고르세요");
            }
            _ => return None,
        }
        Some(vec![])
    }

    // --- 중단점 ---

    /// 커서가 있는 줄의 중단점.
    fn breakpoint_here(&self) -> Option<usize> {
        let code = self.code()?;
        let here = |b: &Breakpoint| b.url == code.url && code.holds(code.cursor, b.line, b.column);
        self.debugger.breakpoints.iter().position(here)
    }

    fn can_break(&mut self) -> bool {
        let problem = match self.code() {
            Some(code) if !code.script => "JS와 HTML에만 중단점을 걸 수 있습니다",
            Some(code) if code.url.is_empty() => {
                "주소가 없는 코드입니다. 여기에는 debugger 문으로만 멈출 수 있습니다"
            }
            Some(_) => return true,
            None => "Sources에서 파일을 열고 줄을 고르세요",
        };
        self.error(problem);
        false
    }

    pub(super) fn toggle_breakpoint(&mut self) -> Vec<Effect> {
        if let Some(n) = self.breakpoint_here() {
            return self.remove_breakpoint(n);
        }
        if !self.can_break() {
            return vec![];
        }
        let Some(code) = self.code() else { return vec![] };
        let (line, column) = code.place();
        let wanted = Breakpoint { url: code.url.clone(), line, column, ..Breakpoint::default() };
        vec![Effect::SetBreakpoint(wanted)]
    }

    pub(super) fn edit_condition(&mut self) -> Vec<Effect> {
        if !self.can_break() {
            return vec![];
        }
        let old = self.breakpoint_here().map(|n| self.debugger.breakpoints[n].clone());
        let Some(code) = self.code() else { return vec![] };
        let (line, column) = code.place();
        let wanted = Breakpoint { url: code.url.clone(), line, column, ..Breakpoint::default() };
        let breakpoint = old.unwrap_or(wanted);
        let condition = breakpoint.condition.clone();
        self.begin_edit(Editing::Condition(breakpoint), &condition);
        vec![]
    }

    pub(super) fn submit_condition(&mut self, old: Breakpoint, condition: String) -> Vec<Effect> {
        let at = self.debugger.breakpoints.iter().position(|b| b.id == old.id && !b.id.is_empty());
        let mut effects = at.map_or(vec![], |n| self.remove_breakpoint(n));
        effects.push(Effect::SetBreakpoint(Breakpoint { id: String::new(), condition, ..old }));
        effects
    }

    fn remove_breakpoint(&mut self, n: usize) -> Vec<Effect> {
        let gone = self.debugger.breakpoints.remove(n);
        self.notice(format!("{}번째 줄의 중단점을 지웠습니다", gone.line + 1));
        vec![Effect::RemoveBreakpoint(gone.id)]
    }

    pub(super) fn on_breakpoint(&mut self, result: Result<Breakpoint, String>) -> Vec<Effect> {
        let new = match result {
            Ok(new) => new,
            Err(error) => {
                self.error(format!("중단점을 걸지 못했습니다: {error}"));
                return vec![];
            }
        };
        let place = |b: &Breakpoint| (b.url.clone(), b.line, b.column);
        let all = &mut self.debugger.breakpoints;
        // 코드가 없는 줄에 걸면 다음 코드로 옮겨 가므로 이미 있는 것과 겹칠 수 있다.
        if all.iter().any(|b| b.id != new.id && place(b) == place(&new)) {
            self.error(format!("{}번째 줄에 이미 중단점이 있습니다", new.line + 1));
            return vec![Effect::RemoveBreakpoint(new.id)];
        }
        let text = match (new.bound, new.condition.is_empty()) {
            (false, _) => "걸어 두었습니다. 이 코드를 불러오면 멈춥니다".into(),
            (_, true) => format!("{}번째 줄에 중단점을 걸었습니다", new.line + 1),
            (_, false) => format!("{}번째 줄에 조건을 걸었습니다: {}", new.line + 1, new.condition),
        };
        all.retain(|b| b.id != new.id);
        all.push(new);
        all.sort_by_key(place);
        self.notice(text);
        vec![]
    }

    /// 다른 탭에 연결해도 같은 주소의 파일에서 멈추게 한다.
    pub(super) fn restore_breakpoints(&mut self) -> Vec<Effect> {
        let mut effects: Vec<_> =
            std::mem::take(&mut self.debugger.breakpoints).into_iter().map(Effect::SetBreakpoint).collect();
        if self.debugger.off {
            effects.push(Effect::EnableBreakpoints(false));
        }
        effects
    }

    /// 탭을 바꿀 때 중단점만 남긴다.
    pub(super) fn reset_debugger(&mut self) {
        let Debugger { breakpoints, off, opened, .. } = std::mem::take(&mut self.debugger);
        self.debugger = Debugger { breakpoints, off, opened, ..Debugger::default() };
        self.suspended = false;
    }
}
