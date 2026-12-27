use super::network::{Headers, RequestEntry, Status};
use crate::cdp::browser::Target;
use crate::text::{human_size, pretty_json, wrap};

/// 한 번에 보여 줄 텍스트의 최대 크기. 전체 내용은 `:w`로 저장한다.
const MAX_TEXT: usize = 1 << 20;

pub enum Popup {
    Tabs { targets: Vec<Target>, cursor: usize },
    Request { serial: u64, body: BodyState, pager: Pager },
    Output { pager: Pager },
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
}

impl Pager {
    pub fn new(text: String, width: usize) -> Pager {
        let mut pager = Pager { text, lines: Vec::new(), scroll: 0 };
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

    pub fn scroll_by(&mut self, delta: isize, page: usize) {
        let last = self.lines.len().saturating_sub(page);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
    }
}

/// 본문을 가져올 수 없는 요청이면 그 이유.
pub fn missing_body(request: &RequestEntry) -> Option<String> {
    match &request.state {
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
    let body = match body {
        BodyState::Waiting => missing_body(request).unwrap_or_default(),
        BodyState::Loading => "본문을 가져오는 중입니다".into(),
        BodyState::Ready(Err(error)) => format!("본문을 가져오지 못했습니다: {error}"),
        BodyState::Ready(Ok(body)) => match body.text() {
            Some("") => "(비어 있음)".into(),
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
