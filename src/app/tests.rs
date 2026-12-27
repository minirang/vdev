use serde_json::{Value, json};

use super::*;

fn target(id: &str) -> Target {
    Target { id: id.into(), title: "제목".into(), url: "http://a/".into(), ws_url: format!("ws://{id}") }
}

fn el(id: i64, name: &str, children: Vec<Value>) -> Value {
    json!({ "nodeId": id, "nodeType": 1, "nodeName": name, "localName": name, "nodeValue": "",
        "childNodeCount": children.len(), "children": children, "attributes": [] })
}

fn text(id: i64, value: &str) -> Value {
    json!({ "nodeId": id, "nodeType": 3, "nodeName": "#text", "localName": "", "nodeValue": value })
}

/// html(1) > body(2) > [텍스트(3), ul(4) > li(5) > a(6), p(7, 자식을 받지 않음)]
fn document() -> Value {
    let mut lazy = el(7, "p", vec![]);
    lazy["childNodeCount"] = 2.into();
    lazy.as_object_mut().unwrap().remove("children");
    let list = el(4, "ul", vec![el(5, "li", vec![el(6, "a", vec![])])]);
    let html = el(1, "html", vec![el(2, "body", vec![text(3, "hi"), list, lazy])]);
    json!({ "root": { "nodeId": 9, "nodeType": 9, "nodeName": "#document", "localName": "", "nodeValue": "",
        "childNodeCount": 1, "children": [html] } })
}

fn app() -> App {
    let mut app = App::new();
    app.update(Msg::Resize(80, 24));
    app.attach(target("t"));
    done(&mut app, Outcome::Attached(target("t")));
    done(&mut app, Outcome::Document(Ok(document())));
    app
}

fn done(app: &mut App, outcome: Outcome) -> Vec<Effect> {
    app.update(Msg::Done { conn: app.conn, outcome })
}

fn event(app: &mut App, method: &str, params: Value) -> Vec<Effect> {
    app.update(Msg::Cdp { conn: app.conn, event: CdpEvent { method: method.into(), params } })
}

fn log(app: &mut App, message: &str) -> Vec<Effect> {
    let args = json!([{ "type": "string", "value": message }]);
    event(app, "Runtime.consoleAPICalled", json!({ "type": "log", "args": args }))
}

fn request(app: &mut App, id: &str, url: &str) {
    let request = json!({ "url": url, "method": "GET", "headers": {} });
    let params = json!({ "requestId": id, "timestamp": 1.0, "type": "Fetch", "request": request });
    event(app, "Network.requestWillBeSent", params);
}

fn finish(app: &mut App, id: &str) -> Vec<Effect> {
    let response = json!({ "status": 200, "mimeType": "application/json", "headers": { "X-A": "1" } });
    event(app, "Network.responseReceived", json!({ "requestId": id, "type": "Fetch", "response": response }));
    event(
        app,
        "Network.loadingFinished",
        json!({ "requestId": id, "timestamp": 2.0, "encodedDataLength": 3 }),
    )
}

/// `"ihi<CR>"`처럼 적은 키를 하나씩 보내고 나온 효과를 모은다.
fn keys(app: &mut App, input: &str) -> Vec<Effect> {
    press(app, input, false)
}

fn press(app: &mut App, input: &str, burst: bool) -> Vec<Effect> {
    let mut effects = Vec::new();
    let mut rest = input;
    while let Some(c) = rest.chars().next() {
        let special = [
            ("<CR>", KeyEvent::from(KeyCode::Enter)),
            ("<Esc>", KeyEvent::from(KeyCode::Esc)),
            ("<Up>", KeyEvent::from(KeyCode::Up)),
            ("<Down>", KeyEvent::from(KeyCode::Down)),
            ("<BS>", KeyEvent::from(KeyCode::Backspace)),
            ("<Tab>", KeyEvent::from(KeyCode::Tab)),
            ("<C-c>", KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            ("<C-d>", KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            ("<C-u>", KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
        ];
        let found = special.into_iter().find(|(name, _)| rest.starts_with(name));
        let (length, key) =
            found.map_or((c.len_utf8(), KeyEvent::from(KeyCode::Char(c))), |(name, key)| (name.len(), key));
        rest = &rest[length..];
        effects.extend(app.update(Msg::Key { key, burst }));
    }
    effects
}

fn export(item: ExportItem) -> Vec<Effect> {
    vec![Effect::Export { item, to: Destination::Clipboard }]
}

// --- 로컬 명령 실행 조건 ---

#[test]
fn only_direct_enter_runs_shell() {
    let mut app = app();
    keys(&mut app, "2i");
    assert_eq!(press(&mut app, "sh`ls`\\n", false), []);
    app.prompt.set("sh`ls`");
    assert_eq!(press(&mut app, "<CR>", true), []);
    assert!(app.status.contains("Enter"), "{}", app.status);
    app.prompt.set("");
    assert_eq!(app.update(Msg::Paste("sh`ls`\r\n".into())), []);
    assert!(app.status.contains("Enter"), "{}", app.status);
    assert!(app.console.is_empty());
    assert_eq!(keys(&mut app, "<CR>"), [Effect::Eval("sh`ls`\n".into())]);
}

#[test]
fn pasted_bang_does_not_run() {
    let mut app = app();
    assert_eq!(press(&mut app, ":!ls<CR>", true), []);
    assert_eq!(app.mode, Mode::Command);
}

#[test]
fn page_data_never_runs_shell() {
    let mut app = app();
    keys(&mut app, "2");
    assert_eq!(log(&mut app, "sh`ls`"), []);
    keys(&mut app, "i1<CR>");
    assert_eq!(done(&mut app, Outcome::Evaluated(Ok(ConsoleEntry::new(Level::Output, "sh`ls`")))), []);
    assert_eq!(app.console.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["sh`ls`", "1", "sh`ls`"]);
}

// --- Elements ---

#[test]
fn moves_and_highlights() {
    let mut app = App::new();
    app.attach(target("t"));
    done(&mut app, Outcome::Attached(target("t")));
    assert_eq!(done(&mut app, Outcome::Document(Ok(document()))), [Effect::Highlight(1)]);
    assert_eq!(keys(&mut app, "j"), [Effect::Highlight(2)]);
    assert_eq!(keys(&mut app, "j"), [], "a text node highlights its element");
    assert_eq!(app.cursor(), 2);
    assert_eq!(keys(&mut app, "j"), [Effect::Highlight(4)]);
    assert_eq!(keys(&mut app, "2"), [Effect::HideHighlight]);
    assert_eq!(keys(&mut app, "1"), [Effect::Highlight(4)]);
    assert_eq!(keys(&mut app, "Gjj"), [Effect::Highlight(7)]);
    assert_eq!(keys(&mut app, "ggk"), [Effect::Highlight(1)]);
}

#[test]
fn folds() {
    let mut app = app();
    keys(&mut app, "jjj");
    assert_eq!(app.dom.rows().len(), 5);
    assert_eq!(keys(&mut app, "l"), []);
    assert_eq!(app.dom.rows().len(), 6);
    assert_eq!(keys(&mut app, "l"), [Effect::Highlight(5)], "an open node moves to its first child");
    assert_eq!(keys(&mut app, "h"), [Effect::Highlight(4)], "a closed node moves to its parent");
    keys(&mut app, "h");
    assert_eq!(app.dom.rows().len(), 5);
    assert_eq!(keys(&mut app, "G<CR>"), [Effect::Highlight(7), Effect::RequestChildren(7)]);
}

#[test]
fn searches_dom() {
    let mut app = app();
    assert_eq!(keys(&mut app, "/buy<CR>"), [Effect::SearchDom("buy".into())]);
    let hits = Outcome::Hits { query: "buy".into(), result: Ok(vec![6, 999, 7]) };
    assert_eq!(done(&mut app, hits), [Effect::Highlight(6)]);
    let state = |app: &App| app.search().map(|s| (s.query.clone(), s.current, s.total));
    assert_eq!(state(&app), Some(("buy".into(), 1, 2)));
    assert_eq!(app.cursor(), 5);
    assert_eq!(keys(&mut app, "n"), [Effect::Highlight(7)]);
    assert_eq!(state(&app), Some(("buy".into(), 2, 2)));
    assert_eq!(keys(&mut app, "n"), [Effect::Highlight(6)]);
    assert_eq!(keys(&mut app, "N"), [Effect::Highlight(7)]);
    done(&mut app, Outcome::Hits { query: "no".into(), result: Ok(vec![]) });
    assert!(app.status.contains("no"));
    assert_eq!(state(&app), None);
}

#[test]
fn search_restarts_when_the_document_changes() {
    let mut app = app();
    keys(&mut app, "/buy<CR>");
    event(&mut app, "DOM.documentUpdated", json!({}));
    let stale = || Outcome::Hits { query: "buy".into(), result: Ok(vec![77]) };
    assert_eq!(done(&mut app, stale()), [Effect::SearchDom("buy".into())]);
    done(&mut app, Outcome::Document(Ok(document())));
    assert_eq!(done(&mut app, stale()), [], "nodes outside the tree (iframes) must not loop");
    assert!(app.status_is_error);
}

#[test]
fn document_updated_reloads() {
    let mut app = app();
    keys(&mut app, "jjj");
    assert_eq!(event(&mut app, "DOM.documentUpdated", json!({})), [Effect::LoadDocument]);
    assert_eq!(done(&mut app, Outcome::Document(Ok(document()))), [Effect::Highlight(1)]);
}

#[test]
fn refreshes_stale_attributes() {
    let mut app = app();
    let effects = event(&mut app, "DOM.inlineStyleInvalidated", json!({ "nodeIds": [4] }));
    assert_eq!(effects, [Effect::RefreshAttributes(vec![4])]);
    done(&mut app, Outcome::Attributes(vec![(4, json!(["style", "x"]))]));
    assert_eq!(app.dom.rows()[3].label, "<ul style=\"x\">");
}

// --- Console, Network ---

#[test]
fn searches_logs() {
    let mut app = app();
    keys(&mut app, "2");
    for message in ["Apple", "banana", "pineAPPLE", "cherry"] {
        log(&mut app, message);
    }
    keys(&mut app, "/apple<CR>");
    assert_eq!((app.cursor(), app.search().map(|s| (s.current, s.total))), (0, Some((1, 2))));
    keys(&mut app, "n");
    assert_eq!(app.cursor(), 2);
    keys(&mut app, "N/<CR>");
    assert_eq!(app.cursor(), 2, "an empty query repeats the last one");
    keys(&mut app, "/kiwi<CR>");
    assert_eq!(app.cursor(), 2);
    assert!(app.status.contains("kiwi"));

    keys(&mut app, "3");
    assert!(app.search().is_none());
    request(&mut app, "1", "http://a/API");
    request(&mut app, "2", "http://a/x");
    keys(&mut app, "/api<CR>");
    assert_eq!(app.cursor(), 0);
}

#[test]
fn follows_tail() {
    let mut app = app();
    keys(&mut app, "2");
    log(&mut app, "0");
    log(&mut app, "1");
    assert_eq!(app.cursor(), 1);
    keys(&mut app, "k");
    log(&mut app, "2");
    assert_eq!(app.cursor(), 0);
    keys(&mut app, "j");
    for n in 3..5002 {
        log(&mut app, &n.to_string());
    }
    assert_eq!(app.console.len(), 5000);
    assert_eq!(app.cursor(), 0, "the selected entry was dropped, the oldest one is selected");
    keys(&mut app, "j");
    log(&mut app, "x");
    assert_eq!(app.console.get(app.cursor()).unwrap().text, "3");
    keys(&mut app, "G");
    log(&mut app, "y");
    assert_eq!(app.console.get(app.cursor()).unwrap().text, "y");
}

#[test]
fn does_not_follow_while_choosing_an_item() {
    for prefix in ["y", ":w"] {
        let mut app = app();
        keys(&mut app, "2");
        log(&mut app, "seen");
        keys(&mut app, prefix);
        log(&mut app, "new");
        assert_eq!(app.cursor(), 0, "{prefix}");
    }
}

#[test]
fn a_searched_item_stays_selected() {
    let mut app = app();
    keys(&mut app, "2");
    log(&mut app, "a");
    log(&mut app, "b");
    keys(&mut app, "/b<CR>");
    log(&mut app, "c");
    assert_eq!(app.cursor(), 1);
    keys(&mut app, "j");
    log(&mut app, "d");
    assert_eq!(app.cursor(), 3, "moving to the last row follows again");
    keys(&mut app, "yy");
    log(&mut app, "e");
    assert_eq!(app.cursor(), 4);
}

#[test]
fn opens_console_entries() {
    let mut app = app();
    keys(&mut app, "2");
    log(&mut app, "a\nb");
    assert_eq!(keys(&mut app, "<CR>"), []);
    assert_eq!(pager(&app).lines, ["a", "b"]);
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text("a\nb".into())));
    keys(&mut app, "q");
    assert!(app.popup.is_none());

    let object = json!([{ "type": "object", "objectId": "o", "description": "Object" }]);
    event(&mut app, "Runtime.consoleAPICalled", json!({ "type": "log", "args": object }));
    let item = ExportItem::RemoteJson { object_id: "o".into(), fallback: "Object".into() };
    assert_eq!(keys(&mut app, "yy"), export(item.clone()));
    assert_eq!(keys(&mut app, "<CR>"), [Effect::Export { item, to: Destination::Popup }]);
    done(&mut app, Outcome::Exported(Ok(Exported::Output("{}".into()))));
    assert_eq!(pager(&app).lines, ["{}"]);
}

fn pager(app: &App) -> &Pager {
    match app.popup.as_ref().unwrap() {
        Popup::Request { pager, .. } | Popup::Output { pager } => pager,
        Popup::Tabs { .. } => panic!("expected a pager"),
    }
}

#[test]
fn shows_requests() {
    let mut app = app();
    keys(&mut app, "3");
    request(&mut app, "1", "http://a/one");
    assert_eq!(keys(&mut app, "<CR>"), []);
    request(&mut app, "2", "http://a/two");
    assert_eq!(app.cursor(), 0, "the list does not move behind an open popup");
    let effects = finish(&mut app, "1");
    let [Effect::FetchBody { serial, id }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(id, "1");
    let body = Body { bytes: b"{\"a\":1}".into() };
    done(&mut app, Outcome::Body { serial: *serial, result: Ok(body) });
    let shown = pager(&app).lines.join("\n");
    for part in ["GET http://a/one", "200", "X-A: 1", "\"a\": 1"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Body("1".into())));
    let effects = keys(&mut app, "yc");
    assert!(
        matches!(&effects[..], [Effect::Export { item: ExportItem::Curl(r), .. }] if r.url == "http://a/one"),
        "{effects:?}"
    );
    assert_eq!(keys(&mut app, "<Esc>j<CR>").len(), 0);
    done(&mut app, Outcome::Body { serial: *serial, result: Ok(Body { bytes: b"late".into() }) });
    assert!(!pager(&app).lines.join("\n").contains("late"), "a late body belongs to another request");
}

#[test]
fn explains_missing_bodies() {
    let mut app = app();
    keys(&mut app, "3");
    request(&mut app, "1", "http://a/old");
    assert_eq!(keys(&mut app, "yy"), []);
    assert!(app.status_is_error);
    let redirect = json!({ "requestId": "1", "timestamp": 2.0, "type": "Fetch",
        "redirectResponse": { "status": 302, "mimeType": "", "headers": {} },
        "request": { "url": "http://a/new", "method": "GET", "headers": {} } });
    event(&mut app, "Network.requestWillBeSent", redirect);
    assert_eq!(keys(&mut app, "ggyy"), []);
    assert!(app.status.contains("리다이렉트"), "{}", app.status);
    assert_eq!(keys(&mut app, "<CR>"), []);
    keys(&mut app, "<Esc>j<CR>");
    finish(&mut app, "1");
    let serial = app.network.entries().get(1).unwrap().serial;
    done(&mut app, Outcome::Body { serial, result: Ok(Body { bytes: vec![0xff, 0, 1] }) });
    assert!(pager(&app).lines.iter().any(|l| l.contains("바이너리") && l.contains('3')));
}

// --- 내보내기와 명령 ---

#[test]
fn yanks_by_view() {
    let mut app = app();
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::OuterHtml(1)));
    assert_eq!(keys(&mut app, "ys"), export(ExportItem::Text("html".into())));
    assert_eq!(keys(&mut app, "yc"), []);
    assert!(app.status.contains("Network"));
    keys(&mut app, "2");
    assert_eq!(keys(&mut app, "yy"), []);
    assert!(app.status_is_error);
    log(&mut app, "m");
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text("m".into())));
    assert_eq!(keys(&mut app, "ys"), []);
    assert!(app.status.contains("Elements"));
}

#[test]
fn runs_commands() {
    let mut app = app();
    let item = ExportItem::OuterHtml(1);
    let file = |force| Destination::File { path: "a b.html".into(), force };
    assert_eq!(keys(&mut app, ":w a b.html<CR>"), [Effect::Export { item: item.clone(), to: file(false) }]);
    assert_eq!(keys(&mut app, ":w! a b.html<CR>"), [Effect::Export { item: item.clone(), to: file(true) }]);
    assert_eq!(
        keys(&mut app, ":!jq . <CR>"),
        [Effect::Export { item, to: Destination::Pipe("jq .".into()) }]
    );
    assert_eq!(keys(&mut app, ":tabs<CR>"), [Effect::ListTabs]);
    assert_eq!(keys(&mut app, ":q<CR>"), [Effect::Quit]);
    assert_eq!(keys(&mut app, "q"), [Effect::Quit]);
    for (command, hint) in [(":w<CR>", "파일"), (":!<CR>", "명령"), (":nope x<CR>", "nope")] {
        assert_eq!(keys(&mut app, command), []);
        assert!(app.status.contains(hint) && app.status_is_error, "{command} {}", app.status);
    }
    assert_eq!(keys(&mut app, ":<CR>:q<BS><BS>j"), [Effect::Highlight(2)]);
}

#[test]
fn clears_the_current_log() {
    let mut app = app();
    log(&mut app, "m");
    request(&mut app, "1", "http://a/");
    keys(&mut app, "2:clear<CR>");
    assert_eq!((app.console.len(), app.network.entries().len()), (0, 1));
    keys(&mut app, "3:clear<CR>");
    assert_eq!(app.network.entries().len(), 0);
    keys(&mut app, "1:clear<CR>");
    assert!(app.status_is_error);
}

#[test]
fn reports_exports() {
    let mut app = app();
    done(&mut app, Outcome::Exported(Ok(Exported::Copied { chars: 12 })));
    assert!(app.status.contains("12") && !app.status_is_error);
    done(&mut app, Outcome::Exported(Err("실패".into())));
    assert!(app.status.contains("실패") && app.status_is_error);
}

#[test]
fn names_the_shell_of_a_copied_curl() {
    let mut app = app();
    done(&mut app, Outcome::Exported(Ok(Exported::CopiedCurl { shell: "pwsh" })));
    assert!(app.status.contains("pwsh") && app.status.contains("curl"));
}

#[test]
fn a_paste_in_normal_mode_does_not_quit() {
    let mut app = app();
    assert_eq!(press(&mut app, "q", true), []);
    assert_eq!(press(&mut app, "q", false), [Effect::Quit]);
}

#[test]
fn shows_help() {
    let mut app = app();
    for open in ["?", ":help<CR>"] {
        keys(&mut app, open);
        assert!(pager(&app).lines.iter().any(|l| l.contains("yc")));
        keys(&mut app, "q");
    }
}

#[test]
fn searches_inside_popups() {
    let mut app = app();
    keys(&mut app, "2");
    log(&mut app, &(0..100).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n"));
    keys(&mut app, "<CR>/LINE 5<CR>");
    let state = |app: &App| app.search().map(|s| (s.query.clone(), s.current, s.total));
    assert_eq!(state(&app), Some(("LINE 5".into(), 1, 11)));
    keys(&mut app, "n");
    assert_eq!((state(&app).unwrap().1, pager(&app).hit), (2, Some(50)));
    assert!((pager(&app).scroll..pager(&app).scroll + app.page()).contains(&50));
    keys(&mut app, "NN");
    assert_eq!(pager(&app).hit, Some(59));
    keys(&mut app, "/nothing<CR>");
    assert!(app.status_is_error && app.popup.is_some());
    keys(&mut app, "q");
    assert!(app.search().is_none(), "the list keeps its own search");
}

#[test]
fn far_jumps_are_centered() {
    let mut app = app();
    keys(&mut app, "2");
    for n in 0..200 {
        log(&mut app, &format!("n{n}."));
    }
    keys(&mut app, "/n50.<CR>");
    assert_eq!((app.cursor(), app.offset()), (50, 39));
    keys(&mut app, "/n52.<CR>");
    assert_eq!((app.cursor(), app.offset()), (52, 39), "no scrolling when it is already visible");
}

// --- 입력 기록과 실행 ---

#[test]
fn recalls_history() {
    let mut app = app();
    keys(&mut app, "2i1<CR>");
    done(&mut app, Outcome::Evaluated(Err("x".into())));
    keys(&mut app, "2<CR>");
    done(&mut app, Outcome::Evaluated(Err("x".into())));
    assert_eq!(keys(&mut app, "draft<Up>"), []);
    assert_eq!(app.prompt.text(), "2");
    keys(&mut app, "<Up><Up>");
    assert_eq!(app.prompt.text(), "1");
    keys(&mut app, "<Down><Down><Down>");
    assert_eq!(app.prompt.text(), "draft");
    keys(&mut app, "<Esc>");
    assert_eq!(app.mode, Mode::Normal);
    keys(&mut app, "i");
    assert_eq!(app.prompt.text(), "draft", "leaving Insert keeps the draft");
}

#[test]
fn one_evaluation_at_a_time() {
    let mut app = app();
    keys(&mut app, "2");
    assert_eq!(keys(&mut app, "i1<CR>"), [Effect::Eval("1".into())]);
    assert!(app.running);
    assert_eq!(keys(&mut app, "2<CR>"), []);
    assert_eq!(app.prompt.text(), "2");
    assert_eq!(keys(&mut app, "<C-c>"), [Effect::Cancel]);
    done(&mut app, Outcome::Evaluated(Err("취소했습니다".into())));
    assert!(!app.running);
    assert_eq!(app.console.iter().map(|e| e.level).collect::<Vec<_>>(), [Level::Input, Level::Error]);
    keys(&mut app, "<C-c>");
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(keys(&mut app, "<C-c>"), []);
    assert!(app.status.contains(":q"));
}

#[test]
fn local_commands_can_be_cancelled() {
    let mut app = app();
    keys(&mut app, ":!sleep 9<CR>");
    assert!(app.running);
    assert_eq!(keys(&mut app, ":!ls<CR>"), []);
    assert!(app.status_is_error);
    assert_eq!(keys(&mut app, "<C-c>"), [Effect::Cancel]);
    done(&mut app, Outcome::Piped(Err("취소했습니다".into())));
    assert!(!app.running && app.status.contains("취소"));
    done(&mut app, Outcome::Piped(Ok("late".into())));
    assert!(app.popup.is_none());

    keys(&mut app, ":!ls<CR>");
    done(&mut app, Outcome::Piped(Ok("a\nb".into())));
    assert_eq!(pager(&app).lines, ["a", "b"]);
    keys(&mut app, "q:!ls<CR>");
    done(&mut app, Outcome::Piped(Ok(String::new())));
    assert!(app.popup.is_none() && app.status.contains("출력 없이"));
    keys(&mut app, ":!ls<CR>");
    done(&mut app, Outcome::Piped(Err("one\ntwo".into())));
    assert_eq!(pager(&app).lines, ["one", "two"]);
}

#[test]
fn needs_a_tab_to_evaluate() {
    let mut app = App::new();
    assert_eq!(keys(&mut app, "2ish`ls`<CR>"), [], "the shell must not run without a page");
    assert_eq!(app.prompt.text(), "sh`ls`");
    assert!(app.status_is_error);
}

#[test]
fn ignores_blank_input_and_other_views() {
    let mut app = app();
    assert_eq!(keys(&mut app, "i"), []);
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.status.contains("Console"));
    keys(&mut app, "2");
    assert_eq!(keys(&mut app, "i  <CR>"), []);
    assert!(app.console.is_empty());
}

// --- 연결 ---

#[test]
fn stale_messages_are_ignored() {
    let mut app = app();
    let conn = app.conn - 1;
    app.update(Msg::Done { conn, outcome: Outcome::Failed("old".into()) });
    app.update(Msg::Closed { conn, reason: "old".into() });
    let params = json!({ "type": "log", "args": [{ "type": "string", "value": "old" }] });
    app.update(Msg::Cdp { conn, event: CdpEvent { method: "Runtime.consoleAPICalled".into(), params } });
    assert!(!app.status.contains("old") && app.target.is_some() && app.console.is_empty());
}

#[test]
fn switches_tabs() {
    let mut app = app();
    log(&mut app, "m");
    request(&mut app, "1", "http://a/");
    keys(&mut app, ":tabs<CR>");
    done(&mut app, Outcome::Tabs(Ok(vec![target("a"), target("t"), target("b")])));
    assert!(matches!(app.popup, Some(Popup::Tabs { cursor: 1, .. })));
    let conn = app.conn + 1;
    assert_eq!(keys(&mut app, "jj<CR>"), [Effect::Attach { target: target("b"), conn }]);
    assert_eq!((app.conn, app.target.is_none(), app.popup.is_none()), (conn, true, true));
    assert_eq!((app.console.len(), app.network.entries().len(), app.dom.rows().len()), (0, 0, 0));
    assert_eq!(done(&mut app, Outcome::Attached(target("b"))), [Effect::LoadDocument]);
    done(&mut app, Outcome::Tabs(Ok(vec![])));
    assert!(app.popup.is_none() && app.status_is_error);
}

#[test]
fn switching_tabs_cancels_evaluation() {
    let mut app = app();
    keys(&mut app, "2i1<CR>");
    let effects = app.attach(target("b"));
    assert_eq!(effects, [Effect::Cancel, Effect::Attach { target: target("b"), conn: app.conn }]);
    assert!(!app.running);
}

#[test]
fn closed_tab_can_be_replaced() {
    let mut app = app();
    app.update(Msg::Closed { conn: app.conn, reason: "탭이 닫혔습니다".into() });
    assert!(app.target.is_none());
    assert!(app.status.contains("탭이 닫혔습니다") && app.status.contains(":tabs"));
    assert_eq!(keys(&mut app, "j"), []);
    assert_eq!(keys(&mut app, ":tabs<CR>"), [Effect::ListTabs]);
}

#[test]
fn tracks_navigation() {
    let mut app = app();
    let url = |app: &App| app.target.as_ref().unwrap().url.clone();
    event(&mut app, "Page.frameNavigated", json!({ "frame": { "id": "t", "url": "http://b/" } }));
    assert_eq!(url(&app), "http://b/");
    event(
        &mut app,
        "Page.frameNavigated",
        json!({ "frame": { "id": "f", "parentId": "t", "url": "http://ad/" } }),
    );
    event(&mut app, "Page.navigatedWithinDocument", json!({ "frameId": "f", "url": "http://ad/2" }));
    assert_eq!(url(&app), "http://b/");
    event(&mut app, "Page.navigatedWithinDocument", json!({ "frameId": "t", "url": "http://b/#x" }));
    assert_eq!(url(&app), "http://b/#x");
}

// --- 스크롤과 빈 상태 ---

#[test]
fn scrolls_naturally() {
    let mut app = app();
    keys(&mut app, "2");
    for n in 0..100 {
        log(&mut app, &n.to_string());
    }
    assert_eq!((app.cursor(), app.offset()), (99, 78));
    keys(&mut app, "k");
    assert_eq!((app.cursor(), app.offset()), (98, 78), "moving inside the screen does not scroll");
    keys(&mut app, "<C-u><C-u>");
    assert_eq!((app.cursor(), app.offset()), (76, 76));
    keys(&mut app, "<C-d>");
    assert_eq!((app.cursor(), app.offset()), (87, 76));
    app.update(Msg::Resize(80, 7));
    assert_eq!((app.cursor(), app.offset()), (87, 83));
}

#[test]
fn scrolls_popups() {
    let mut app = app();
    keys(&mut app, "2");
    log(&mut app, &(0..100).map(|n| n.to_string()).collect::<Vec<_>>().join("\n"));
    keys(&mut app, "<CR>jj<C-d>");
    let scroll = |app: &App| pager(app).scroll;
    assert_eq!(scroll(&app), 13);
    keys(&mut app, "Gj");
    assert_eq!(scroll(&app), 100 - app.page());
    keys(&mut app, "ggk");
    assert_eq!(scroll(&app), 0);
}

#[test]
fn empty_views_are_safe() {
    let mut app = App::new();
    for view in "123".chars() {
        for (width, height) in [(80, 24), (0, 0), (1, 1)] {
            app.update(Msg::Resize(width, height));
            let all = "jkhlgG<C-d><C-u>nN<CR>yyysyc<Esc>gg<Tab>/x<CR>n:w a<CR>:!x<CR><Up><Down>";
            keys(&mut app, &format!("{view}{all}"));
        }
    }
    done(&mut app, Outcome::Document(Ok(json!({}))));
    done(&mut app, Outcome::Hits { query: "x".into(), result: Ok(vec![1]) });
    assert_eq!(app.cursor(), 0);
}
