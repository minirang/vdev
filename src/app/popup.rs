use super::SearchState;
use super::code::Code;
use super::network::{Headers, RequestEntry, Status};
use crate::cdp::browser::Target;
use crate::text::{human_size, pretty_json, wrap};

/// 한 번에 보여 줄 텍스트의 최대 크기. 전체 내용은 `:w`로 저장한다.
const MAX_TEXT: usize = 1 << 20;

/// 이보다 큰 JSON은 들여쓰지 않는다. 그동안 화면이 멈추기 때문이다.
const MAX_JSON: usize = 2 << 20;

const MAX_MESSAGES: usize = 200;

pub enum Popup {
    Tabs {
        targets: Vec<Target>,
        cursor: usize,
        search: Option<SearchState>,
    },
    Request {
        serial: u64,
        body: BodyState,
        pager: Pager,
    },
    Output {
        pager: Pager,
    },
    /// 선택한 요소의 스타일을 고친다. 줄은 `App::styles_all`에 있다.
    Styles {
        cursor: usize,
        top: usize,
        search: Option<SearchState>,
    },
    /// Sources에서 연 파일.
    Code(Box<Code>),
    /// 호출 스택과 변수, 중단점. 줄은 `Debugger::rows`에 있다.
    Debug {
        cursor: usize,
        top: usize,
    },
    /// 콘솔에서 JS를 실행할 곳. 줄은 `App::spots`에 있다.
    Places {
        cursor: usize,
    },
    /// 요청 가로채기 규칙.
    Rules {
        cursor: usize,
        top: usize,
    },
}

/// 응답 본문의 원본 바이트.
#[derive(Clone, Debug)]
pub struct Body {
    pub bytes: Vec<u8>,
}

impl Body {
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok().filter(|s| !s.contains('\0'))
    }
}

pub enum BodyState {
    Waiting,
    Loading,
    Ready(Result<Body, String>),
}

pub struct Pager {
    pub text: String,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub search: Option<SearchState>,
    /// 검색으로 찾은 줄.
    pub hit: Option<usize>,
}

impl Pager {
    pub fn new(text: String, width: usize) -> Pager {
        let mut pager = Pager { text, lines: Vec::new(), scroll: 0, search: None, hit: None };
        pager.layout(width);
        pager
    }

    pub fn layout(&mut self, width: usize) {
        let shown = &self.text[..self.text.floor_char_boundary(MAX_TEXT)];
        self.lines = wrap(shown, width);
        if shown.len() < self.text.len() {
            self.lines.push("… 나머지는 생략했습니다. :w 파일로 전체를 저장할 수 있습니다".into());
        }
    }

    /// 다음이나 이전에 `query`가 든 줄로 간다. 없으면 `false`.
    pub fn find(&mut self, query: &str, forward: bool, page: usize) -> bool {
        let wanted = query.to_lowercase();
        let lines = self.lines.iter().enumerate();
        let hits: Vec<usize> =
            lines.filter(|(_, l)| l.to_lowercase().contains(&wanted)).map(|(n, _)| n).collect();
        let found = next_hit(&hits, self.hit, forward);
        self.hit = found.map(|n| hits[n]);
        self.search = found.map(|n| SearchState { query: query.into(), total: hits.len(), current: n + 1 });
        if let Some(hit) = self.hit.filter(|hit| !(self.scroll..self.scroll + page).contains(hit)) {
            self.scroll = hit.saturating_sub(page / 2);
            self.scroll_by(0, page);
        }
        found.is_some()
    }

    pub fn scroll_by(&mut self, delta: isize, page: usize) {
        let last = self.lines.len().saturating_sub(page);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
    }
}

/// 정렬된 `hits`에서 `from` 다음이나 이전 항목의 순번. 끝에서는 반대편으로 돌아간다.
pub fn next_hit(hits: &[usize], from: Option<usize>, forward: bool) -> Option<usize> {
    let last = hits.len().checked_sub(1)?;
    let next = match (from, forward) {
        (Some(from), true) => hits.iter().position(|h| *h > from),
        (Some(from), false) => hits.iter().rposition(|h| *h < from),
        (None, _) => None,
    };
    Some(next.unwrap_or(if forward { 0 } else { last }))
}

/// 본문을 가져올 수 없는 요청이면 그 이유.
pub fn missing_body(request: &RequestEntry) -> Option<String> {
    match &request.state {
        _ if !request.messages.is_empty() || request.kind == "WebSocket" => {
            Some("위의 메시지가 전부입니다".into())
        }
        Status::Pending => Some("응답을 기다리는 중입니다".into()),
        Status::Failed(error) => Some(format!("요청이 실패했습니다: {error}")),
        Status::Done if request.redirected => Some("리다이렉트 응답에는 본문이 없습니다".into()),
        Status::Done => None,
    }
}

pub fn describe(request: &RequestEntry, body: &BodyState) -> String {
    let mut out = format!("{} {}\n", request.method, request.url);
    let mut facts = Vec::new();
    facts.extend(request.http_status.map(|s| s.to_string()));
    facts.extend(Some(request.mime.clone()).filter(|m| !m.is_empty()));
    facts.extend(request.size.map(human_size));
    facts.extend(request.millis().map(|ms| format!("{ms} ms")));
    out.push_str(&facts.join(" · "));

    let mut section = |title: &str, content: String| {
        if !content.is_empty() {
            out.push_str(&format!("\n\n── {title} ──\n{content}"));
        }
    };
    section("요청 헤더", header_lines(&request.request_headers));
    let sent = request.post_data.clone().unwrap_or_default();
    section("요청 본문", pretty_json(&sent).unwrap_or(sent));
    section("응답 헤더", header_lines(&request.response_headers));
    let messages = request.messages.iter().rev().take(MAX_MESSAGES).rev();
    let messages: Vec<_> =
        messages.map(|m| format!("{} {}", if m.sent { "↑" } else { "↓" }, m.text)).collect();
    let hidden = request.dropped + request.messages.len() - messages.len();
    let title = match hidden {
        0 => "메시지".into(),
        _ => format!("메시지 (앞의 {hidden}개 생략)"),
    };
    section(&title, messages.join("\n"));
    if request.kind == "WebSocket" {
        return out;
    }
    let body = match body {
        BodyState::Waiting => missing_body(request).unwrap_or_default(),
        BodyState::Loading => "본문을 가져오는 중입니다".into(),
        BodyState::Ready(Err(error)) => format!("본문을 가져오지 못했습니다: {error}"),
        BodyState::Ready(Ok(body)) => match body.text() {
            Some("") => "(비어 있음)".into(),
            Some(text) if text.len() > MAX_JSON => text.into(),
            Some(text) => pretty_json(text).unwrap_or_else(|| text.into()),
            None => format!("바이너리 {}바이트. :w 파일로 저장할 수 있습니다", body.bytes.len()),
        },
    };
    section("응답 본문", body);
    out
}

fn header_lines(headers: &Headers) -> String {
    let lines: Vec<_> = headers
        .iter()
        // 같은 이름의 헤더가 여러 개면 CDP가 줄바꿈으로 이어서 보낸다.
        .flat_map(|(name, value)| value.split('\n').map(move |v| format!("{name}: {v}")))
        .collect();
    lines.join("\n")
}
