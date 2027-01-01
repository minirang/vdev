//! 요청 가로채기. 규칙에 맞는 요청을 막거나, 멈추거나, 다른 응답으로 답한다.

use super::edit::Editing;
use super::network::Headers;
use super::*;
use crate::text::clean;

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Block,
    /// 보내기 전에 멈춰서 고칠 수 있게 한다.
    Stop,
    Answer(Answer),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub headers: Headers,
    pub body: String,
    /// Sources에서 고친 파일.
    pub file: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// `*`는 아무 글자나 여러 개.
    pub pattern: String,
    pub on: bool,
    pub reply: Reply,
}

impl Rule {
    pub fn name(&self) -> String {
        match &self.reply {
            Reply::Block => "block".into(),
            Reply::Stop => "stop".into(),
            Reply::Answer(answer) => answer.status.to_string(),
        }
    }
}

/// 보내기 전에 멈춘 요청.
#[derive(Clone, Debug, PartialEq)]
pub struct Held {
    pub id: String,
    /// Network 목록의 요청 id.
    pub request: String,
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Option<String>,
    /// 본문이 있지만 Chrome이 내용을 주지 않았다.
    pub hidden_body: bool,
}

/// 멈춘 요청을 어떻게 할지.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub method: Option<String>,
    pub url: Option<String>,
    pub headers: Option<Headers>,
    pub body: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    Continue(Changes),
    Answer(Answer),
    Block,
}

#[derive(Default)]
pub struct Interceptor {
    pub rules: Vec<Rule>,
    pub held: Vec<Held>,
}

impl Interceptor {
    /// 나중에 만든 규칙이 먼저다.
    fn rule_for(&self, url: &str) -> Option<&Rule> {
        self.rules.iter().rev().find(|r| r.on && glob(&r.pattern, url))
    }

    pub fn active(&self) -> usize {
        self.rules.iter().filter(|r| r.on).count()
    }

    pub fn is_held(&self, request: &str) -> bool {
        self.held.iter().any(|h| h.request == request)
    }

    /// Sources에서 고친 파일의 내용.
    pub fn edited(&self, url: &str) -> Option<&str> {
        let url = without_fragment(url);
        self.rules.iter().rev().find_map(|r| match &r.reply {
            Reply::Answer(answer) if answer.file && r.on && r.pattern == url => Some(&*answer.body),
            _ => None,
        })
    }

    fn patterns(&self) -> Vec<String> {
        // Chrome은 `?`도 아무 글자 하나로 읽는다.
        let escape = |p: &str| p.replace('\\', "\\\\").replace('?', "\\?");
        self.rules.iter().filter(|r| r.on).map(|r| escape(&r.pattern)).collect()
    }
}

/// `*`만 특별하게 읽는다.
fn glob(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = text.strip_prefix(first) else { return false };
    let Some(last) = parts.next_back() else { return rest.is_empty() };
    for part in parts {
        let Some(at) = rest.find(part) else { return false };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or_default()
}

/// 첫 줄, 헤더, 빈 줄, 본문.
fn message(first: &str, headers: &Headers, body: &str) -> String {
    let mut out = format!("{first}\n");
    for (name, value) in headers {
        value.split('\n').for_each(|v| out.push_str(&format!("{name}: {v}\n")));
    }
    out + "\n" + body
}

fn parse_message(text: &str) -> Result<(String, Headers, String), String> {
    let (head, body) = text.split_once("\n\n").unwrap_or((text.trim_end(), ""));
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default().trim().to_string();
    let header = |line: &str| {
        let (name, value) =
            line.split_once(':').ok_or_else(|| format!("헤더가 아닙니다: {}", clean(line)))?;
        Ok((name.trim().to_string(), value.trim().to_string()))
    };
    let headers: Result<Headers, String> = lines.filter(|l| !l.trim().is_empty()).map(header).collect();
    Ok((first, headers?, body.into()))
}

/// 본문을 바꾸면 맞지 않게 되거나, 브라우저가 알아서 붙이는 헤더.
fn is_transport(name: &str) -> bool {
    let name = name.to_lowercase();
    let all =
        ["content-encoding", "content-length", "transfer-encoding", "connection", "keep-alive", "alt-svc"];
    name.starts_with(':') || all.contains(&&*name)
}

/// `200`, 헤더, 본문으로 된 편집기의 내용.
pub fn answer_text(request: &RequestEntry, body: &str) -> String {
    let status = request.http_status.unwrap_or(200);
    let mut headers = request.response_headers.clone();
    headers.retain(|(name, _)| !is_transport(name));
    if headers.is_empty() {
        headers.push(("content-type".into(), "application/json; charset=utf-8".into()));
    }
    message(&status.to_string(), &headers, &pretty_json(body).unwrap_or_else(|| body.into()))
}

fn parse_answer(text: &str) -> Result<Answer, String> {
    let (status, headers, body) = parse_message(text)?;
    let status = status.split_whitespace().next().and_then(|s| s.parse().ok());
    let status = status.filter(|s| (200..600).contains(s));
    let status = status.ok_or("첫 줄에 상태 코드를 적으세요. 예: 200")?;
    Ok(Answer { status, headers, body, file: false })
}

impl App {
    /// 켜진 규칙을 Chrome에 알린다.
    pub(super) fn sync_rules(&mut self) -> Effect {
        let patterns = self.intercept.patterns();
        if patterns.is_empty() {
            // 가로채기를 끄면 Chrome이 멈춘 요청을 그대로 보낸다.
            self.intercept.held.clear();
        }
        Effect::SetRules(patterns)
    }

    pub(super) fn on_request_paused(&mut self, params: &Value) -> Vec<Effect> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let request = &params["request"];
        let (id, url) = (text(&params["requestId"]), text(&request["url"]));
        let pass = Verdict::Continue(Changes::default());
        let preflight = request["method"] == "OPTIONS";
        let reply = self.intercept.rule_for(&url).map(|r| r.reply.clone());
        let verdict = match reply {
            Some(Reply::Block) => Verdict::Block,
            // 브라우저가 먼저 보내는 확인 요청에 답하면 CORS 검사에서 떨어진다.
            Some(Reply::Answer(_)) if preflight => pass,
            Some(Reply::Answer(answer)) => {
                self.network.mark_answered(params["networkId"].as_str().unwrap_or_default());
                Verdict::Answer(answer)
            }
            Some(Reply::Stop) => {
                let body = request["postData"].as_str().map(String::from);
                let held = Held {
                    id,
                    request: text(&params["networkId"]),
                    method: text(&request["method"]),
                    url,
                    headers: network::headers(&request["headers"]),
                    hidden_body: body.is_none() && request["hasPostData"] == true,
                    body,
                };
                let name = readable_url(&held.url);
                self.intercept.held.push(held);
                self.notice(format!("요청을 멈췄습니다. Network에서 e 고치기, c 보내기: {name}"));
                return vec![];
            }
            None => pass,
        };
        vec![Effect::Answer { id, verdict }]
    }

    /// 선택한 요청이 멈춰 있으면 그것.
    fn selected_held(&self) -> Option<usize> {
        let id = &self.selected_request()?.id;
        self.intercept.held.iter().position(|h| h.request == *id)
    }

    /// 선택한 요청을, 아니면 가장 먼저 멈춘 요청을 보낸다.
    pub(super) fn continue_request(&mut self) -> Option<Vec<Effect>> {
        if self.view != View::Network || self.intercept.held.is_empty() {
            return None;
        }
        let held = self.intercept.held.remove(self.selected_held().unwrap_or(0));
        self.notice(format!("보냈습니다: {}", readable_url(&held.url)));
        Some(vec![Effect::Answer { id: held.id, verdict: Verdict::Continue(Changes::default()) }])
    }

    pub(super) fn drop_request(&mut self) -> Vec<Effect> {
        let Some(n) = self.selected_held() else {
            self.error("멈춘 요청만 취소할 수 있습니다. b로 이 주소의 요청을 멈추게 하세요");
            return vec![];
        };
        let held = self.intercept.held.remove(n);
        self.notice(format!("취소했습니다: {}", readable_url(&held.url)));
        vec![Effect::Answer { id: held.id, verdict: Verdict::Block }]
    }

    /// 선택한 요청의 주소를 막거나 멈추는 규칙을 넣고 뺀다.
    pub(super) fn toggle_rule(&mut self, reply: Reply) -> Vec<Effect> {
        let Some(url) = self.selected_request().map(|r| without_fragment(&r.url).to_string()) else {
            self.error("선택한 요청이 없습니다");
            return vec![];
        };
        let same = |r: &Rule| r.on && r.reply == reply && r.pattern == url;
        if let Some(n) = self.intercept.rules.iter().position(same) {
            self.intercept.rules.remove(n);
            self.notice(if reply == Reply::Block { "막지 않습니다" } else { "멈추지 않습니다" });
        } else {
            self.notice(if reply == Reply::Block {
                "이 주소의 요청을 막습니다. s로 규칙 보기"
            } else {
                "이 주소의 다음 요청부터 보내기 전에 멈춥니다. s로 규칙 보기"
            });
            self.intercept.rules.retain(|r| r.reply != reply || r.pattern != url);
            self.intercept.rules.push(Rule { pattern: url, on: true, reply });
        }
        vec![self.sync_rules()]
    }

    /// Network의 `e`. 멈춘 요청이면 요청을, 아니면 응답을 고친다.
    pub(super) fn edit_request(&mut self) -> Vec<Effect> {
        if let Some(n) = self.selected_held() {
            let held = self.intercept.held[n].clone();
            let body = held.body.clone().unwrap_or_default();
            let text = message(&format!("{} {}", held.method, held.url), &held.headers, &body);
            let hidden = held.hidden_body;
            self.begin_edit(Editing::Request(Box::new(held)), &text);
            if hidden {
                self.notice("이 요청의 본문은 보여 줄 수 없습니다. 비워 두면 원래 본문을 보냅니다");
            }
            return vec![];
        }
        let Some(request) = self.selected_request().cloned() else {
            self.error("선택한 요청이 없습니다");
            return vec![];
        };
        let url = without_fragment(&request.url).to_string();
        if let Some(n) = self.intercept.rules.iter().position(|r| r.pattern == url && is_answer(r)) {
            return self.edit_rule(n);
        }
        if missing_body(&request).is_some() {
            self.open_answer(url, Ok(answer_text(&request, "{}")));
            return vec![];
        }
        vec![Effect::LoadAnswer(Box::new(request))]
    }

    pub(super) fn open_answer(&mut self, url: String, text: Result<String, String>) {
        let free = self.mode == Mode::Normal
            && self.view == View::Network
            && matches!(self.popup, None | Some(Popup::Request { .. } | Popup::Rules { .. }));
        match text {
            _ if !free => {}
            Ok(text) if self.fits_editor(&text) => {
                self.begin_edit(Editing::Answer { pattern: url, file: false }, &text);
            }
            Ok(_) => {}
            Err(error) => self.error(error),
        }
    }

    pub(super) fn submit_answer(&mut self, pattern: String, file: bool, text: String) -> Vec<Effect> {
        match parse_answer(&text) {
            Ok(answer) => {
                self.notice("저장했습니다. 다음 요청부터 이 응답을 받습니다. s로 규칙 보기");
                self.put_answer(pattern, Answer { file, ..answer })
            }
            Err(error) => {
                self.reopen_editor(Editing::Answer { pattern, file }, &text, error);
                vec![]
            }
        }
    }

    fn put_answer(&mut self, pattern: String, answer: Answer) -> Vec<Effect> {
        let rule = Rule { pattern, on: true, reply: Reply::Answer(answer) };
        let rules = &mut self.intercept.rules;
        match rules.iter_mut().find(|r| r.pattern == rule.pattern && is_answer(r)) {
            Some(old) => *old = rule,
            None => rules.push(rule),
        }
        vec![self.sync_rules()]
    }

    pub(super) fn submit_request(&mut self, held: Held, text: String) -> Vec<Effect> {
        let parsed = parse_message(&text).and_then(|(first, headers, body)| {
            let (method, url) = first.split_once(' ').ok_or("첫 줄은 `메서드 주소`로 적으세요")?;
            if !url.contains("://") {
                return Err("주소를 http://부터 적으세요".into());
            }
            Ok((method.trim().to_string(), url.trim().to_string(), headers, body))
        });
        let (method, url, headers, body) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                self.reopen_editor(Editing::Request(Box::new(held)), &text, error);
                return vec![];
            }
        };
        let Some(n) = self.intercept.held.iter().position(|h| h.id == held.id) else {
            self.error("기다리는 동안 요청이 이미 끝났습니다");
            return vec![];
        };
        self.intercept.held.remove(n);
        self.notice("고쳐서 보냈습니다");
        // 바꾸지 않은 것은 Chrome에 맡긴다.
        let changes = Changes {
            method: Some(method).filter(|m| *m != held.method),
            url: Some(url).filter(|u| *u != held.url),
            headers: Some(headers).filter(|h| *h != held.headers),
            body: Some(body).filter(|b| *b != held.body.clone().unwrap_or_default()),
        };
        vec![Effect::Answer { id: held.id, verdict: Verdict::Continue(changes) }]
    }

    // --- 고친 파일 ---

    /// 고친 내용으로 답하게 한다. 지금 Chrome은 실행 중인 JS를 바꿀 수 없어서 새로고침해야 적용된다.
    pub(super) fn submit_file(
        &mut self,
        resource: Resource,
        sheet: Option<String>,
        text: String,
    ) -> Vec<Effect> {
        let url = without_fragment(&resource.url).to_string();
        let same = |r: &&RequestEntry| without_fragment(&r.url) == url && missing_body(r).is_none();
        let request = self.network.entries().iter().rev().find(same);
        let mut headers = request.map(|r| r.response_headers.clone()).unwrap_or_default();
        // 고친 내용은 UTF-8이다.
        headers.retain(|(name, _)| !is_transport(name) && !name.eq_ignore_ascii_case("content-type"));
        let kind = match resource.kind.as_str() {
            "Script" => "text/javascript",
            "Stylesheet" => "text/css",
            _ => "text/html",
        };
        headers.push(("content-type".into(), format!("{kind}; charset=utf-8")));
        let mut effects =
            self.put_answer(url, Answer { status: 200, headers, body: text.clone(), file: true });
        if let Some(code) = self.code_mut() {
            code.set_text(text.clone());
        }
        match sheet {
            Some(sheet) => {
                self.positions.in_flight += 1;
                effects.push(Effect::Edit(Edit::Sheet { sheet, text }));
            }
            None => self.notice("저장했습니다. r로 새로고침하면 적용됩니다. dd로 원래대로"),
        }
        effects
    }

    /// Sources 목록의 `dd`.
    pub(super) fn restore_file(&mut self) -> Vec<Effect> {
        let url = self.sources.get(self.cursor()).map(|r| without_fragment(&r.url).to_string());
        let edited =
            |r: &Rule| matches!(&r.reply, Reply::Answer(a) if a.file) && Some(&r.pattern) == url.as_ref();
        let Some(n) = self.intercept.rules.iter().position(edited) else {
            self.error("고친 파일만 되돌릴 수 있습니다");
            return vec![];
        };
        self.intercept.rules.remove(n);
        self.notice("고친 내용을 버렸습니다. r로 새로고침하면 원래 파일을 읽습니다");
        vec![self.sync_rules()]
    }

    // --- 규칙 화면 ---

    pub(super) fn open_rules(&mut self) -> Vec<Effect> {
        if matches!(self.popup, Some(Popup::Request { .. })) {
            self.under = self.popup.take();
        }
        self.popup = Some(Popup::Rules { cursor: 0, top: 0 });
        vec![]
    }

    pub(super) fn act_in_rules(&mut self, action: Action, cursor: usize) -> Option<Vec<Effect>> {
        match action {
            Action::Styles => {
                self.popup = self.under.take();
                return Some(vec![]);
            }
            Action::Add | Action::NewRule => {
                self.begin_edit(Editing::Pattern(None), "stop ");
                return Some(vec![]);
            }
            Action::Open | Action::Edit | Action::Toggle | Action::Delete => {}
            _ => return None,
        }
        if cursor >= self.intercept.rules.len() {
            self.error("규칙이 없습니다. a로 추가하세요");
            return Some(vec![]);
        }
        match action {
            Action::Toggle => self.intercept.rules[cursor].on ^= true,
            Action::Delete => {
                self.intercept.rules.remove(cursor);
                let last = self.intercept.rules.len().saturating_sub(1);
                if let Some(Popup::Rules { cursor, .. }) = &mut self.popup {
                    *cursor = (*cursor).min(last);
                }
            }
            _ => return Some(self.edit_rule(cursor)),
        }
        Some(vec![self.sync_rules()])
    }

    fn edit_rule(&mut self, n: usize) -> Vec<Effect> {
        let rule = self.intercept.rules[n].clone();
        match rule.reply {
            Reply::Answer(answer) => {
                let text = message(&answer.status.to_string(), &answer.headers, &answer.body);
                if self.fits_editor(&text) {
                    self.begin_edit(Editing::Answer { pattern: rule.pattern, file: answer.file }, &text);
                }
            }
            _ => self.begin_edit(Editing::Pattern(Some(n)), &format!("{} {}", rule.name(), rule.pattern)),
        }
        vec![]
    }

    /// `block 주소`, `stop 주소`, `404 주소`.
    pub(super) fn submit_pattern(&mut self, n: Option<usize>, text: &str) -> Vec<Effect> {
        let (word, pattern) = text.trim().split_once(char::is_whitespace).unwrap_or((text.trim(), ""));
        let status = word.parse().ok().filter(|s| (200..600).contains(s));
        let reply = match (word, status) {
            ("block", _) => Some(Reply::Block),
            ("stop", _) => Some(Reply::Stop),
            (_, Some(status)) => {
                let headers = vec![("content-type".into(), "application/json; charset=utf-8".into())];
                Some(Reply::Answer(Answer { status, headers, body: String::new(), file: false }))
            }
            _ => None,
        };
        let pattern = pattern.trim();
        let Some(reply) = reply.filter(|_| !pattern.is_empty()) else {
            self.begin_edit(Editing::Pattern(n), text);
            self.error("`stop 주소`, `block 주소`, `404 주소`로 적으세요. 주소에 *를 쓸 수 있습니다");
            return vec![];
        };
        // 주소의 일부만 적으면 그 글자가 든 모든 주소로 본다.
        let whole = pattern.contains("://") || pattern.contains('*');
        let pattern = if whole { pattern.into() } else { format!("*{pattern}*") };
        let rule = Rule { pattern, on: true, reply };
        match n.and_then(|n| self.intercept.rules.get_mut(n)) {
            Some(old) => *old = rule,
            None => {
                self.intercept.rules.push(rule);
                let last = self.intercept.rules.len() - 1;
                if let Some(Popup::Rules { cursor, .. }) = &mut self.popup {
                    *cursor = last;
                }
            }
        }
        vec![self.sync_rules()]
    }
}

fn is_answer(rule: &Rule) -> bool {
    matches!(rule.reply, Reply::Answer(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_patterns() {
        for (pattern, url, want) in [
            ("http://a/x?y=1", "http://a/x?y=1", true),
            ("http://a/x", "http://a/xy", false),
            ("*ads*", "http://ads.com/", true),
            ("http://a/*.js", "http://a/b/c.js", true),
            ("http://a/*.js", "http://a/b/c.json", false),
            ("*a*a", "ba", false),
            ("*", "", true),
        ] {
            assert_eq!(glob(pattern, url), want, "{pattern} {url}");
        }
    }

    #[test]
    fn messages_survive_a_round_trip() {
        let headers: Headers = vec![("Set-Cookie".into(), "a=1\nb=2".into()), ("X".into(), "1:2".into())];
        let text = message("200", &headers, "{\n\n}\n");
        let answer = parse_answer(&text).unwrap();
        assert_eq!((answer.status, answer.body.as_str()), (200, "{\n\n}\n"));
        let pairs: Vec<_> = answer.headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(pairs, [("Set-Cookie", "a=1"), ("Set-Cookie", "b=2"), ("X", "1:2")]);
        assert_eq!(parse_answer("204").unwrap().status, 204);
        assert!(parse_answer("ok\n\n").is_err() && parse_answer("200\nbad\n\n").is_err());
    }
}
