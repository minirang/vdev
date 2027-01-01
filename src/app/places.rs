//! 콘솔에서 JS를 실행할 곳. 탭, iframe, 워커.

use super::*;

/// JS를 실행할 자리.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Place {
    #[default]
    Top,
    Context {
        session: FrameNo,
        id: u64,
    },
    /// 디버거가 멈춘 호출 스택과 그 자리의 변수들.
    CallFrame {
        id: String,
        scopes: Vec<String>,
    },
}

/// 새로고침해도 같은 곳을 가리키는 이름.
#[derive(Clone, Debug, PartialEq)]
pub enum Spot {
    Frame(String),
    Worker(FrameNo),
}

struct Context {
    session: FrameNo,
    id: u64,
    frame: Option<String>,
}

struct Worker {
    session: FrameNo,
    /// 탭이 대신 알려 주는 로그에 적힌 id.
    target: String,
    name: String,
}

#[derive(Default)]
pub(super) struct Places {
    contexts: Vec<Context>,
    /// 프레임의 주소.
    urls: HashMap<String, String>,
    workers: Vec<Worker>,
    chosen: Option<Spot>,
}

impl Places {
    /// 워커에서 직접 받은 로그를 탭이 한 번 더 알려 줬는지.
    pub fn repeats(&self, params: &Value) -> bool {
        let entry = &params["entry"];
        entry["source"] == "worker" && self.workers.iter().any(|w| entry["workerId"] == *w.target)
    }

    pub fn forget_session(&mut self, session: FrameNo) {
        self.contexts.retain(|c| c.session != session);
        self.workers.retain(|w| w.session != session);
    }

    pub fn clear_contexts(&mut self, session: FrameNo) {
        self.contexts.retain(|c| c.session != session);
    }
}

fn short(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').find(|s| !s.is_empty()).map_or_else(|| url.into(), readable_url)
}

impl App {
    pub(super) fn on_place_event(&mut self, method: &str, params: &Value) {
        let session = params["session"].as_u64().unwrap_or_default();
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        match method {
            "Target.attached" => {
                let info = &params["targetInfo"];
                let (kind, url, title) = (text(&info["type"]), text(&info["url"]), text(&info["title"]));
                let target = text(&info["targetId"]);
                if kind == "iframe" {
                    self.places.urls.entry(target).or_insert(url);
                    return;
                }
                let name = if title.is_empty() || title.contains("://") { short(&url) } else { title };
                let label = if kind == "worker" { "워커" } else { "서비스 워커" };
                self.places.workers.push(Worker { session, target, name: format!("{label} {name}") });
            }
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                let data = &context["auxData"];
                // 확장 프로그램의 것은 뺀다. 워커에는 이 값이 없다.
                if data["isDefault"] != false {
                    let id = context["id"].as_u64().unwrap_or_default();
                    let frame = data["frameId"].as_str().map(String::from);
                    self.places.contexts.retain(|c| (c.session, c.id) != (session, id));
                    self.places.contexts.push(Context { session, id, frame });
                }
            }
            "Runtime.executionContextDestroyed" => {
                let id = params["executionContextId"].as_u64();
                self.places.contexts.retain(|c| c.session != session || Some(c.id) != id);
            }
            "Page.frames" => {
                let mut trees = vec![&params["frameTree"]];
                while let Some(tree) = trees.pop() {
                    self.places.urls.insert(text(&tree["frame"]["id"]), text(&tree["frame"]["url"]));
                    trees.extend(tree["childFrames"].as_array().into_iter().flatten());
                }
            }
            // 사라졌거나 다른 프로세스로 옮겨 갔다.
            "Page.frameDetached" => {
                let gone = |c: &Context| {
                    c.session == session && params["frameId"] == c.frame.as_deref().unwrap_or("")
                };
                self.places.contexts.retain(|c| !gone(c));
            }
            "Page.frameNavigated" => {
                self.places.urls.insert(text(&params["frame"]["id"]), text(&params["frame"]["url"]));
            }
            _ => {}
        }
    }

    /// 고를 수 있는 곳과 보여 줄 이름. 첫 번째는 탭이다.
    pub fn spots(&self) -> Vec<(Option<Spot>, String)> {
        let top = self.target.as_ref().map(|t| &t.id);
        let mut spots = vec![(None, "페이지".to_string())];
        for context in &self.places.contexts {
            if let Some(frame) = context.frame.as_ref().filter(|f| Some(*f) != top) {
                let url = self.places.urls.get(frame).map_or("", |u| u);
                let name = if url.is_empty() || url == "about:blank" {
                    "(빈 문서)".into()
                } else {
                    readable_url(url)
                };
                spots.push((Some(Spot::Frame(frame.clone())), format!("iframe {name}")));
            }
        }
        for worker in &self.places.workers {
            spots.push((Some(Spot::Worker(worker.session)), worker.name.clone()));
        }
        spots
    }

    /// 입력 줄에 보일, 고른 곳의 짧은 이름. 탭이면 `None`.
    pub fn place_name(&self) -> Option<String> {
        if let Some(frame) = self.debugger.held_frame() {
            return Some(format!("{}()", frame.name));
        }
        match self.places.chosen.as_ref()? {
            Spot::Frame(frame) => {
                let url = self.places.urls.get(frame)?;
                Some(format!("iframe {}", short(url)))
            }
            Spot::Worker(session) => {
                self.places.workers.iter().find(|w| w.session == *session).map(|w| w.name.clone())
            }
        }
    }

    pub(super) fn place(&self) -> Place {
        if let Some(frame) = self.debugger.held_frame() {
            return Place::CallFrame { id: frame.id.clone(), scopes: frame.scopes() };
        }
        let Some(spot) = &self.places.chosen else { return Place::Top };
        let mut contexts = self.places.contexts.iter().rev();
        let found = contexts.find(|c| match spot {
            Spot::Frame(frame) => c.frame.as_ref() == Some(frame),
            Spot::Worker(session) => c.session == *session,
        });
        found.map_or(Place::Top, |c| Place::Context { session: c.session, id: c.id })
    }

    /// 고른 곳이 사라졌으면 탭으로 돌리고 `true`. 엉뚱한 곳에서 실행하지 않게 한다.
    pub(super) fn lost_place(&mut self) -> bool {
        let lost = self.places.chosen.is_some() && self.place() == Place::Top;
        if lost {
            self.places.chosen = None;
            self.completer.forget();
        }
        lost
    }

    pub(super) fn open_places(&mut self) -> Vec<Effect> {
        let spots = self.spots();
        if spots.len() == 1 {
            self.places.chosen = None;
            self.error("이 페이지에는 iframe이나 워커가 없습니다");
            return vec![];
        }
        let cursor = spots.iter().position(|(s, _)| *s == self.places.chosen).unwrap_or(0);
        self.popup = Some(Popup::Places { cursor });
        vec![]
    }

    pub(super) fn act_in_places(&mut self, action: Action, cursor: usize) -> Option<Vec<Effect>> {
        match action {
            Action::Styles => self.popup = None,
            Action::Open | Action::Insert => {
                let spots = self.spots();
                let (spot, name) = spots.get(cursor)?.clone();
                self.popup = None;
                self.places.chosen = spot;
                self.completer.forget();
                self.notice(format!("이제 콘솔의 JS를 여기서 실행합니다: {name}"));
                self.enter_prompt(Mode::Insert);
            }
            _ => return None,
        }
        Some(vec![])
    }
}
