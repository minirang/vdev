use serde_json::{Value, json};

use super::*;

fn target(id: &str) -> Target {
    Target { id: id.into(), title: "제목".into(), url: "http://a/".into() }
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
            ("<C-e>", KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
            ("<C-d>", KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            ("<C-u>", KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            ("<C-a>", KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            ("<C-r>", KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            ("<C-s>", KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            ("<C-x>", KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
        ];
        let found = special.into_iter().find(|(name, _)| rest.starts_with(name));
        let (length, key) =
            found.map_or((c.len_utf8(), KeyEvent::from(KeyCode::Char(c))), |(name, key)| (name.len(), key));
        rest = &rest[length..];
        effects.extend(app.update(Msg::Key { key, burst }));
    }
    // 자동 완성은 따로 확인한다.
    effects.retain(|e| !matches!(e, Effect::Complete { .. }));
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
    assert_eq!(keys(&mut app, "<CR>"), [eval("sh`ls`\n")]);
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
    let effects = done(&mut app, Outcome::Document(Ok(document())));
    assert!(matches!(effects[..], [Effect::Restore { root: 9, .. }, Effect::Highlight(1)]), "{effects:?}");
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

fn eval(source: &str) -> Effect {
    Effect::Eval { source: source.into(), place: Place::Top }
}

fn eval_at(frame: &str, source: &str) -> Effect {
    let place = Place::CallFrame { id: frame.into(), scopes: vec![frame.into()] };
    Effect::Eval { source: source.into(), place }
}

fn pager(app: &App) -> &Pager {
    match app.popup.as_ref().unwrap() {
        Popup::Request { pager, .. } | Popup::Output { pager } => pager,
        _ => panic!("expected a pager"),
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
    assert_eq!(keys(&mut app, "q"), []);
    assert!(app.status.contains("한 번 더"));
    assert_eq!(keys(&mut app, "jq").len(), 1, "only the highlight moves");
    assert_eq!(keys(&mut app, "q"), [Effect::Quit]);
    keys(&mut app, "k");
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
    assert_eq!(press(&mut app, "qq", false), [Effect::Quit]);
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
    assert_eq!((app.cursor(), app.offset()), (50, 40));
    keys(&mut app, "/n52.<CR>");
    assert_eq!((app.cursor(), app.offset()), (52, 40), "no scrolling when it is already visible");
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
    assert_eq!(keys(&mut app, "i1<CR>"), [eval("1")]);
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
    keys(&mut app, "i");
    assert_eq!((app.view, app.mode), (View::Console, Mode::Insert), "i works from any view");
    keys(&mut app, "<Esc>");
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
fn searches_the_tab_list() {
    let mut app = app();
    let tab =
        |id: &str, title: &str, url: &str| Target { id: id.into(), title: title.into(), url: url.into() };
    let tabs =
        vec![tab("a", "Mail", "http://m/"), tab("b", "문서", "http://Docs/"), tab("c", "docs", "http://c/")];
    done(&mut app, Outcome::Tabs(Ok(tabs)));
    let cursor = |app: &App| match &app.popup {
        Some(Popup::Tabs { cursor, .. }) => *cursor,
        _ => panic!("expected the tab list"),
    };
    keys(&mut app, "/docs<CR>");
    assert_eq!((cursor(&app), app.search().unwrap().total), (1, 2));
    keys(&mut app, "n");
    assert_eq!((cursor(&app), app.search().unwrap().current), (2, 2));
    keys(&mut app, "n");
    assert_eq!(cursor(&app), 1);
    keys(&mut app, "/none<CR>");
    assert!(cursor(&app) == 1 && app.status_is_error);
    assert!(matches!(&keys(&mut app, "<CR>")[..], [Effect::Attach { target, .. }] if target.id == "b"));
}

#[test]
fn explains_a_page_stopped_by_a_dialog() {
    let mut app = app();
    event(&mut app, "Page.javascriptDialogOpening", json!({ "type": "alert", "message": "안녕" }));
    assert!(
        app.status_is_error && app.status.contains("브라우저에서 닫으세요") && app.status.contains("안녕")
    );
    event(&mut app, "Page.javascriptDialogClosed", json!({ "result": true }));
    assert_eq!(app.status, "");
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
    assert!(app.status.contains("허용"), "reconnecting may ask for permission");
    done(&mut app, Outcome::Tabs(Ok(vec![target("a")])));
    assert_eq!(app.status, "");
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
    assert_eq!((app.cursor(), app.offset()), (99, 79));
    keys(&mut app, "k");
    assert_eq!((app.cursor(), app.offset()), (98, 79), "moving inside the screen does not scroll");
    keys(&mut app, "<C-u><C-u>");
    assert_eq!((app.cursor(), app.offset()), (78, 78));
    keys(&mut app, "<C-d>");
    assert_eq!((app.cursor(), app.offset()), (88, 78));
    app.update(Msg::Resize(80, 7));
    assert_eq!((app.cursor(), app.offset()), (88, 84));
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
    for view in "123456".chars() {
        for (width, height) in [(80, 24), (0, 0), (1, 1)] {
            app.update(Msg::Resize(width, height));
            let all = "ddfFsJKjkhlgG<C-d><C-u>nN<CR>yyysyc<Esc>gg<Tab>/x<CR>n:w a<CR>:!x<CR><Up><Down>";
            keys(&mut app, &format!("{view}{all}"));
        }
    }
    done(&mut app, Outcome::Document(Ok(json!({}))));
    done(&mut app, Outcome::Hits { query: "x".into(), result: Ok(vec![1]) });
    assert_eq!(app.cursor(), 0);
}

// --- DevTools 패널 ---

#[test]
fn filters_keep_the_selection_on_the_same_item() {
    let mut app = app();
    keys(&mut app, "2");
    for (kind, message) in [("log", "a"), ("error", "b"), ("log", "c"), ("error", "d")] {
        let args = json!([{ "type": "string", "value": message }]);
        event(&mut app, "Runtime.consoleAPICalled", json!({ "type": kind, "args": args }));
    }
    let text = |app: &App| app.selected_log().unwrap().text.clone();
    keys(&mut app, "f");
    assert_eq!((app.visible(View::Console), text(&app)), (vec![1, 3], "d".into()));
    keys(&mut app, "k");
    log(&mut app, "hidden");
    assert_eq!(text(&app), "b");
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text("b".into())));
    for n in 0..5000 {
        log(&mut app, &n.to_string());
    }
    assert_eq!((app.cursor(), app.visible(View::Console).len()), (0, 0));
    keys(&mut app, "i1<CR>");
    assert_eq!(app.console_filter, 0, "results must not be hidden by a filter");

    keys(&mut app, "<Esc>3");
    request(&mut app, "1", "http://a/");
    keys(&mut app, "ff");
    assert!(app.visible(View::Network).is_empty());
    assert_eq!(keys(&mut app, "yy<CR>"), []);
    keys(&mut app, "FF");
    assert_eq!(app.visible(View::Network), [0]);
}

#[test]
fn loads_styles_once_per_element_when_wide() {
    let mut app = app();
    assert_eq!(app.update(Msg::Resize(120, 24)), [Effect::LoadStyles(1)]);
    assert_eq!(keys(&mut app, "jjj"), [Effect::Highlight(2), Effect::Highlight(4)], "waits for the answer");
    let styles = |node| Outcome::Styles {
        node,
        matched: json!({}),
        box_model: json!({ "model": { "width": 7, "height": 8 } }),
    };
    assert_eq!(done(&mut app, styles(1)), [Effect::LoadStyles(4)]);
    assert!(app.styles.is_empty(), "the answer was for another element");
    assert_eq!(done(&mut app, styles(4)), []);
    assert_eq!(app.styles[0].text, "7 × 8");
    let changed = json!({ "nodeId": 4, "name": "class", "value": "x" });
    assert_eq!(event(&mut app, "DOM.attributeModified", changed), [Effect::LoadStyles(4)]);
}

#[test]
fn opens_styles_on_narrow_screens() {
    let mut app = app();
    assert_eq!(keys(&mut app, "s"), [Effect::LoadStyles(1)]);
    done(
        &mut app,
        Outcome::Styles {
            node: 1,
            matched: json!({}),
            box_model: json!({ "model": { "width": 7, "height": 8 } }),
        },
    );
    assert_eq!(app.styles_all[0].text, "7 × 8");
    assert!(matches!(app.popup, Some(Popup::Styles { .. })));
}

#[test]
fn refreshes_the_visible_panel_only() {
    let mut app = app();
    assert_eq!(app.update(Msg::Tick), []);
    let load = Effect::LoadStorage { origin: "http://a".into() };
    assert_eq!(keys(&mut app, "5"), [Effect::HideHighlight, load]);
    assert_eq!(app.update(Msg::Tick), [], "the last request is still running");
    done(&mut app, Outcome::Storage(vec![]));
    assert_eq!(app.update(Msg::Tick).len(), 1);
    done(&mut app, Outcome::Storage(vec![]));
    keys(&mut app, "d");
    assert_eq!(app.update(Msg::Tick), [], "the list must not move while choosing an item");
    keys(&mut app, "<Esc>");
    assert_eq!(keys(&mut app, "6"), [Effect::LoadMetrics]);
    done(&mut app, Outcome::Metrics { metrics: json!({}), vitals: Value::Null });
    assert_eq!(keys(&mut app, "4"), [Effect::LoadSources]);
    done(&mut app, Outcome::Sources(Ok(vec![])));
    assert_eq!(app.update(Msg::Tick), []);
    event(&mut app, "Page.loadEventFired", json!({}));
    assert_eq!(app.update(Msg::Tick), [Effect::LoadSources]);
}

fn stored(key: &str) -> StorageItem {
    StorageItem {
        area: Area::Local,
        key: key.into(),
        value: r#"{"a":1}"#.into(),
        scope: None,
        flags: String::new(),
    }
}

#[test]
fn manages_storage() {
    let mut app = app();
    keys(&mut app, "5");
    let rows = |names: &[&str]| {
        let items = names.iter().map(|k| StorageRow::Item(stored(k)));
        Outcome::Storage([StorageRow::Header(Area::Local, names.len())].into_iter().chain(items).collect())
    };
    done(&mut app, rows(&["b", "c"]));
    assert_eq!(keys(&mut app, "dd"), [], "a heading cannot be deleted");
    keys(&mut app, "jj");
    app.update(Msg::Tick);
    done(&mut app, rows(&["a", "b", "c"]));
    assert_eq!(app.cursor(), 3, "the same item stays selected");
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text(r#"{"a":1}"#.into())));
    assert_eq!(press(&mut app, "dd", true), [], "a paste must not delete anything");
    let delete = Effect::DeleteStorage { origin: "http://a".into(), item: stored("c") };
    assert_eq!(keys(&mut app, "dd"), [delete]);
    keys(&mut app, "<CR>");
    assert!(pager(&app).lines.contains(&"  \"a\": 1".to_string()));
    keys(&mut app, "q3");
    assert!(keys(&mut app, "dd").is_empty() && app.status_is_error);
}

#[test]
fn shows_source_files_with_line_numbers() {
    let mut app = app();
    keys(&mut app, "4");
    let file = Resource { frame: "t".into(), url: "http://a/x.js".into(), kind: "Script".into(), size: 1 };
    done(&mut app, Outcome::Sources(Ok(vec![file.clone()])));
    let item = ExportItem::Resource {
        resource: file.clone(),
        script: None,
        sheet: None,
        request: None,
        edited: None,
    };
    assert_eq!(keys(&mut app, "<CR>"), [Effect::LoadCode(item.clone())]);
    done(&mut app, Outcome::Code { item, result: Ok("a\nb".into()) });
    assert_eq!(app.code().unwrap().rows.len(), 2);
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text("a\nb".into())));
}

#[test]
fn opens_the_start_url_after_attaching() {
    let mut app = App::new();
    app.start_url = Some("http://a/".into());
    app.attach(target("t"));
    let open = Effect::Navigate("http://a/".into());
    assert_eq!(done(&mut app, Outcome::Attached(target("t"))), [Effect::LoadDocument, open]);
    app.attach(target("t"));
    assert_eq!(done(&mut app, Outcome::Attached(target("t"))), [Effect::LoadDocument]);
}

#[test]
fn reloads_and_navigates() {
    let mut app = app();
    assert_eq!(keys(&mut app, "r"), [Effect::Reload { hard: false }]);
    assert_eq!(keys(&mut app, "R"), [Effect::Reload { hard: true }]);
    assert_eq!(press(&mut app, "r", true), []);
    assert_eq!(
        keys(&mut app, ":goto localhost:3000<CR>"),
        [Effect::Navigate("http://localhost:3000".into())]
    );
    assert_eq!(keys(&mut app, ":goto<CR>"), []);
    assert!(app.status_is_error);
}

// --- 편집 ---

/// `.a { color: red; /* margin: 1px; */ width: 3px }`가 적용된 요소의 스타일 화면.
fn styled() -> App {
    let mut app = app();
    assert_eq!(keys(&mut app, "s"), [Effect::LoadStyles(1)]);
    assert_eq!(done(&mut app, rule()), []);
    app
}

fn rule() -> Outcome {
    let at = |from: usize, to: usize| json!({ "startLine": 2, "startColumn": from, "endLine": 2, "endColumn": to });
    let property =
        |name: &str, value: &str, range: Value| json!({ "name": name, "value": value, "range": range });
    let mut off = property("margin", "1px", at(16, 34));
    off["disabled"] = true.into();
    let style = json!({ "styleSheetId": "s", "range": at(3, 46), "cssText": " color: red; /* margin: 1px; */ width: 3px ",
        "cssProperties": [property("color", "red", at(4, 15)), off, property("width", "3px", at(35, 45))] });
    let inline = json!({ "styleSheetId": "i", "range": { "startLine": 0, "startColumn": 0, "endLine": 0, "endColumn": 0 },
        "cssText": "", "cssProperties": [] });
    let rule = json!({ "matchingSelectors": [0], "rule": { "origin": "regular", "style": style,
        "selectorList": { "text": ".a, .b", "selectors": [{ "text": ".a", "range": at(0, 2) }, { "text": ".b", "range": at(4, 6) }] } } });
    let browser = json!({ "rule": { "origin": "user-agent", "selectorList": { "text": "html" },
        "style": { "cssProperties": [{ "name": "display", "value": "block" }] } } });
    let matched = json!({ "inlineStyle": inline, "matchedCSSRules": [browser, rule] });
    Outcome::Styles { node: 1, matched, box_model: Value::Null }
}

fn css(effects: Vec<Effect>) -> (String, String) {
    match effects.into_iter().next() {
        Some(Effect::Edit(Edit::Style { sheet, text, .. })) => (sheet, text),
        other => panic!("expected a style edit: {other:?}"),
    }
}

fn edited(app: &mut App, effects: Vec<Effect>) -> Vec<Effect> {
    match effects.into_iter().next() {
        Some(Effect::Edit(edit)) => done(app, Outcome::Edited { edit, result: Ok(()) }),
        other => panic!("expected an edit: {other:?}"),
    }
}

#[test]
fn edits_a_declaration() {
    let mut app = styled();
    // element.style { / } / .a { / color
    keys(&mut app, "jjj<CR>");
    assert_eq!((app.mode, app.prompt.text()), (Mode::Edit, "color: red"));
    let effects = keys(&mut app, "<BS><BS><BS>blue<CR>");
    assert_eq!(css(effects), ("s".into(), " color: blue; /* margin: 1px; */ width: 3px ".into()));
    assert!(app.mode == Mode::Normal && matches!(app.popup, Some(Popup::Styles { .. })));
}

#[test]
fn an_unchanged_or_cancelled_declaration_is_left_alone() {
    let mut app = styled();
    assert_eq!(keys(&mut app, "jjj<CR><CR>"), []);
    assert_eq!(keys(&mut app, "<CR>x<Esc>"), []);
    assert_eq!(app.mode, Mode::Normal);
    assert_eq!(keys(&mut app, "<CR><C-u>blue<CR>"), [], "a declaration needs a colon");
    assert!(app.status_is_error && app.mode == Mode::Edit && app.prompt.text() == "blue");
}

#[test]
fn an_emptied_declaration_is_removed() {
    let mut app = styled();
    let effects = keys(&mut app, "jjj<CR><C-u><CR>");
    assert_eq!(css(effects).1, "  /* margin: 1px; */ width: 3px ");
    assert_eq!(css(keys(&mut styled(), "jjjdd")).1, "  /* margin: 1px; */ width: 3px ");
}

#[test]
fn adds_a_declaration() {
    let effects = keys(&mut styled(), "atop: 0<CR>");
    assert_eq!(css(effects), ("i".into(), "top: 0;".into()));
    let effects = keys(&mut styled(), "jjatop: 0;<CR>");
    assert_eq!(css(effects).1, " color: red; /* margin: 1px; */ width: 3px; top: 0; ");
}

#[test]
fn toggles_a_declaration() {
    assert_eq!(css(keys(&mut styled(), "jjj ")).1, " /* color: red; */ /* margin: 1px; */ width: 3px ");
    assert_eq!(css(keys(&mut styled(), "jjjj ")).1, " color: red; margin: 1px; width: 3px ");
}

#[test]
fn nudges_numbers_one_at_a_time() {
    let mut app = styled();
    let effects = keys(&mut app, "jjjjj<C-a><C-a>");
    assert_eq!(effects.len(), 1, "the second edit would use positions from before the first one");
    assert!(css(effects).1.ends_with("width: 4px; "), "{:?}", app.status);
    let mut app = styled();
    let effects = keys(&mut app, "jjjjj<C-x>");
    assert_eq!(edited(&mut app, effects), [Effect::LoadStyles(1)]);
    done(&mut app, rule());
    assert_eq!(keys(&mut app, "<C-x>").len(), 1);
}

#[test]
fn browser_styles_are_read_only() {
    let mut app = styled();
    for key in ["<CR>", "a", " ", "dd"] {
        assert_eq!(keys(&mut app, &format!("G{key}")), [], "{key}");
        assert!(app.status_is_error && app.mode == Mode::Normal, "{key}");
    }
}

#[test]
fn the_full_style_text_returns_to_the_style_list() {
    let mut app = styled();
    assert_eq!(keys(&mut app, "jjjyy"), export(ExportItem::Text("color: red;".into())));
    keys(&mut app, "v");
    assert!(pager(&app).text.contains(".a {\n  color: red;\n"), "{}", pager(&app).text);
    keys(&mut app, "q");
    assert!(matches!(app.popup, Some(Popup::Styles { cursor: 3, .. })));
    keys(&mut app, "q");
    assert!(app.popup.is_none());
}

#[test]
fn edits_html() {
    let mut app = app();
    keys(&mut app, "jjj");
    assert_eq!(keys(&mut app, "e"), [Effect::LoadHtml(4)]);
    done(&mut app, Outcome::Html { node: 4, result: Ok("<ul>\n</ul>".into()) });
    assert!(app.mode == Mode::Edit && app.editor().is_some());
    assert_eq!(keys(&mut app, "ix<CR>"), [], "Enter adds a line");
    assert_eq!(app.prompt.text(), "x\n<ul>\n</ul>");
    let effects = keys(&mut app, "<C-s>");
    assert_eq!(effects, [Effect::Edit(Edit::Html { node: 4, html: "x\n<ul>\n</ul>".into() })]);
    // Chrome은 답하기 전에 바뀐 노드를 알린다.
    event(&mut app, "DOM.childNodeRemoved", json!({ "parentNodeId": 2, "nodeId": 4 }));
    let node = el(30, "ol", vec![]);
    event(&mut app, "DOM.childNodeInserted", json!({ "parentNodeId": 2, "previousNodeId": 3, "node": node }));
    edited(&mut app, effects);
    assert_eq!(app.dom.selected, 30);
    assert!(app.status.contains('u'), "{}", app.status);
    assert_eq!(keys(&mut app, "u"), [Effect::Edit(Edit::Undo(0))]);
    assert_eq!(keys(&mut app, "u"), []);
    assert!(app.status_is_error);
    assert_eq!(keys(&mut app, "<C-r>"), [Effect::Edit(Edit::Redo(0))]);
}

#[test]
fn edited_html_is_not_lost_by_accident() {
    let mut app = app();
    keys(&mut app, "e");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    keys(&mut app, "ix<Esc><Esc><Esc><Esc>");
    assert_eq!((app.mode, app.prompt.text()), (Mode::Edit, "x<html>"), "Esc is a reflex");
    assert!(app.status.contains(":q!"), "{}", app.status);
    keys(&mut app, ":q!<CR>");
    assert_eq!(app.mode, Mode::Normal);
    keys(&mut app, "e");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    keys(&mut app, "jl<Esc>");
    assert_eq!(app.mode, Mode::Normal, "nothing to lose");
    // 키가 몰려 와도 Vim 명령으로 읽지만, 적용하거나 닫지는 않는다.
    keys(&mut app, "e");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    assert_eq!(press(&mut app, "ddZZ:w<CR>", true), []);
    assert_eq!((app.mode, app.prompt.text()), (Mode::Edit, ""));
    keys(&mut app, "<Esc>");
    press(&mut app, "idd<CR>", true);
    assert_eq!(app.prompt.text(), "dd\n");
    app.update(Msg::Paste("x\r\ny".into()));
    assert_eq!(app.prompt.text(), "dd\nx\ny");
    keys(&mut app, "<Esc>");
    keys(&mut app, ":q!<CR>");

    let edit = Edit::Html { node: 1, html: "typed".into() };
    done(&mut app, Outcome::Edited { edit, result: Err("no".into()) });
    assert!(app.mode == Mode::Edit && app.prompt.text() == "typed" && app.status_is_error);
}

#[test]
fn late_html_does_not_interrupt() {
    let mut app = app();
    keys(&mut app, "e2i");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    assert_eq!(app.mode, Mode::Insert);
    let mut app = self::app();
    keys(&mut app, "ej");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    assert_eq!(app.mode, Mode::Normal, "another node was selected meanwhile");
}

#[test]
fn deletes_nodes_and_stays_in_place() {
    let mut app = app();
    assert_eq!(press(&mut app, "ddu ", true), [], "a paste must not change the page");
    let effects = keys(&mut app, "jjjdd");
    assert_eq!(effects.last(), Some(&Effect::Edit(Edit::Remove(4))));
    event(&mut app, "DOM.childNodeRemoved", json!({ "parentNodeId": 2, "nodeId": 4 }));
    edited(&mut app, effects.into_iter().rev().collect());
    assert_eq!(app.dom.selected, 7, "the next sibling takes its place");
}

#[test]
fn shows_a_whole_node() {
    let mut app = app();
    let whole = |node| vec![Effect::Export { item: ExportItem::OuterHtml(node), to: Destination::Popup }];
    assert_eq!(keys(&mut app, "v"), whole(1));
    keys(&mut app, "jj");
    assert_eq!(keys(&mut app, "<CR>"), whole(3), "Enter has nothing to unfold here");
}

#[test]
fn edits_storage_values() {
    let mut app = app();
    keys(&mut app, "5");
    let item = |area, value: &str| StorageItem {
        area,
        key: "k".into(),
        value: value.into(),
        scope: None,
        flags: String::new(),
    };
    let rows = [Area::Local, Area::Cookies].map(|area| StorageRow::Item(item(area, "1")));
    done(&mut app, Outcome::Storage(rows.to_vec()));
    let set = Effect::SetStorage { origin: "http://a".into(), item: item(Area::Local, "21") };
    assert_eq!(keys(&mut app, "ei2<C-s>"), [set]);
}

#[test]
fn the_styles_pane_keeps_its_place_for_the_same_element() {
    let mut app = app();
    app.update(Msg::Resize(120, 5));
    done(&mut app, rule());
    keys(&mut app, "J");
    assert!(app.styles_scroll > 0);
    done(&mut app, rule());
    assert!(app.styles_scroll > 0, "the page changed the same element");
    keys(&mut app, "j");
    let Outcome::Styles { matched, box_model, .. } = rule() else { unreachable!() };
    done(&mut app, Outcome::Styles { node: 2, matched, box_model });
    assert_eq!(app.styles_scroll, 0);
}

#[test]
fn edits_selectors() {
    let mut app = styled();
    keys(&mut app, "jj<CR>");
    assert_eq!((app.mode, app.prompt.text()), (Mode::Edit, ".a, .b"));
    assert_eq!(keys(&mut app, "<CR>"), [], "nothing changed");
    let range = json!({ "startLine": 2, "startColumn": 0, "endLine": 2, "endColumn": 6 });
    let edit = Edit::Selector { sheet: "s".into(), range, selector: ".c".into() };
    assert_eq!(keys(&mut app, "<CR><C-u>.c<CR>"), [Effect::Edit(edit)]);
    let mut app = styled();
    keys(&mut app, "<CR>");
    assert_eq!(app.prompt.text(), "", "element.style has no selector, so this adds a declaration");
}

#[test]
fn adds_a_rule_and_goes_to_it() {
    let mut app = app();
    done(&mut app, Outcome::Attributes(vec![(1, json!(["class", "x y:z"]))]));
    keys(&mut app, "s");
    done(&mut app, rule());
    keys(&mut app, "o");
    assert_eq!(app.prompt.text(), "html.x.y\\:z");
    let effects = keys(&mut app, "<C-u>.b<CR>");
    assert_eq!(effects, [Effect::Edit(Edit::Rule { frame: "t".into(), selector: ".b".into() })]);
    edited(&mut app, effects);
    let Outcome::Styles { mut matched, box_model, .. } = rule() else { unreachable!() };
    let range = json!({ "startLine": 0, "startColumn": 4, "endLine": 0, "endColumn": 4 });
    let style = json!({ "styleSheetId": "new", "range": range, "cssText": "", "cssProperties": [] });
    let added =
        json!({ "rule": { "origin": "inspector", "style": style, "selectorList": { "text": ".b" } } });
    matched["matchedCSSRules"].as_array_mut().unwrap().insert(1, added);
    done(&mut app, Outcome::Styles { node: 1, matched, box_model });
    assert_eq!(css(keys(&mut app, "atop: 0<CR>")), ("new".into(), "top: 0;".into()));
}

#[test]
fn edits_cookies() {
    let mut app = app();
    keys(&mut app, "5");
    let item = StorageItem { area: Area::Cookies, scope: Some(("a".into(), "/".into())), ..stored("k") };
    done(&mut app, Outcome::Storage(vec![StorageRow::Item(item.clone())]));
    assert_eq!(keys(&mut app, "e"), [Effect::LoadCookie(item)]);
    let old = json!({ "name": "k" });
    done(&mut app, Outcome::Cookie(Ok((old.clone(), "k=1".into()))));
    let set = |original: &str, text: &str, old| Effect::SetCookie {
        page: "http://a/".into(),
        old,
        original: original.into(),
        text: text.into(),
    };
    assert_eq!(keys(&mut app, "ix<Esc>:w<CR>"), [set("k=1", "xk=1", old)]);
    keys(&mut app, "a");
    assert_eq!(keys(&mut app, "n=2<CR>"), [set("", "n=2", Value::Null)]);
}

#[test]
fn adds_storage_items() {
    let mut app = app();
    keys(&mut app, "5");
    done(&mut app, Outcome::Storage(vec![StorageRow::Header(Area::Local, 0)]));
    keys(&mut app, "a");
    let item = StorageItem { value: "v=1".into(), ..stored("k") };
    assert_eq!(keys(&mut app, "k=v=1<CR>"), [Effect::SetStorage { origin: "http://a".into(), item }]);
    assert_eq!(keys(&mut app, "ax<CR>"), []);
    assert!(app.status_is_error && app.mode == Mode::Edit && app.prompt.text() == "x");
}

// --- 실시간 갱신 ---

#[test]
fn the_tab_list_follows_the_browser() {
    let mut app = app();
    assert_eq!(app.update(Msg::TabsChanged), [], "nobody is looking");
    let list = |ids: &[&str]| ids.iter().map(|id| target(id)).collect::<Vec<_>>();
    done(&mut app, Outcome::Tabs(Ok(list(&["a", "b", "c"]))));
    keys(&mut app, "gg/제목<CR>");
    let ids = |app: &App| match &app.popup {
        Some(Popup::Tabs { targets, cursor, .. }) => {
            (targets.iter().map(|t| t.id.clone()).collect::<String>(), targets[*cursor].id.clone())
        }
        _ => panic!("expected the tab list"),
    };
    assert_eq!(ids(&app).1, "b");
    assert_eq!(app.update(Msg::TabsChanged), [Effect::RefreshTabs]);
    assert_eq!(app.update(Msg::TabsChanged), [], "waits for the answer");
    let effects = done(&mut app, Outcome::TabsRefreshed(list(&["d", "c", "b"])));
    assert_eq!(effects, [Effect::RefreshTabs], "something changed meanwhile");
    assert_eq!(ids(&app), ("bcd".into(), "b".into()), "rows keep their order");
    done(&mut app, Outcome::TabsRefreshed(list(&["d", "c"])));
    assert_eq!(ids(&app), ("cd".into(), "c".into()));
    done(&mut app, Outcome::TabsRefreshed(vec![]));
    assert!(app.popup.is_none() && app.status_is_error);
}

#[test]
fn an_open_node_follows_the_page() {
    let mut app = app();
    keys(&mut app, "v");
    done(&mut app, Outcome::Exported(Ok(Exported::Output("old".into()))));
    let changed = |app: &mut App| {
        event(app, "DOM.attributeModified", json!({ "nodeId": 4, "name": "class", "value": "x" }))
    };
    let refresh = || Effect::Refresh(ExportItem::OuterHtml(1));
    let answer = |text: &str| Outcome::Refreshed { item: ExportItem::OuterHtml(1), result: Ok(text.into()) };
    assert_eq!(changed(&mut app), [refresh()]);
    assert_eq!(changed(&mut app), []);
    assert_eq!(done(&mut app, answer("new")), [], "at most one immediate refresh per second");
    assert_eq!(pager(&app).lines, ["new"]);
    assert_eq!(app.update(Msg::Tick), [refresh()]);
    keys(&mut app, "q?");
    done(&mut app, answer("late"));
    assert!(pager(&app).text.contains("Elements"), "a late answer must not replace another screen");
}

#[test]
fn open_files_and_the_file_list_follow_the_page() {
    let mut app = app();
    keys(&mut app, "4");
    let file =
        Resource { frame: "t".into(), url: "http://a/x.css".into(), kind: "Stylesheet".into(), size: 1 };
    done(&mut app, Outcome::Sources(Ok(vec![file.clone()])));
    assert_eq!(app.update(Msg::Tick), []);
    let header = json!({ "header": { "styleSheetId": "s", "sourceURL": "http://a/x.css" } });
    event(&mut app, "CSS.styleSheetAdded", header);
    assert_eq!(app.update(Msg::Tick), [Effect::LoadSources]);
    done(&mut app, Outcome::Sources(Ok(vec![file.clone()])));
    let item = ExportItem::Resource {
        resource: file,
        script: None,
        sheet: Some("s".into()),
        request: None,
        edited: None,
    };
    assert_eq!(keys(&mut app, "<CR>"), [Effect::LoadCode(item.clone())]);
    done(&mut app, Outcome::Code { item: item.clone(), result: Ok("a".into()) });
    let effects = event(&mut app, "CSS.styleSheetChanged", json!({ "styleSheetId": "s" }));
    assert_eq!(effects, [Effect::Refresh(item.clone())]);
    done(&mut app, Outcome::Refreshed { item, result: Ok("b".into()) });
    assert_eq!(app.code().unwrap().text, "b");
}

#[test]
fn an_open_storage_value_follows_the_page() {
    let mut app = app();
    keys(&mut app, "5");
    let rows = |value: &str| {
        Outcome::Storage(vec![StorageRow::Item(StorageItem { value: value.into(), ..stored("k") })])
    };
    done(&mut app, rows("1"));
    keys(&mut app, "<CR>");
    assert_eq!(app.update(Msg::Tick).len(), 1);
    done(&mut app, rows("2"));
    assert_eq!(pager(&app).lines, ["2"]);
}

#[test]
fn styles_follow_changes_elsewhere() {
    let mut app = styled();
    let changed = json!({ "nodeId": 2, "name": "class", "value": "x" });
    assert_eq!(event(&mut app, "DOM.attributeModified", changed), [Effect::LoadStyles(1)]);
    keys(&mut app, "jjj");
    let Outcome::Styles { mut matched, box_model, .. } = rule() else { unreachable!() };
    let above = json!({ "rule": { "origin": "regular", "selectorList": { "text": ".new" },
        "style": { "cssProperties": [{ "name": "top", "value": "0" }] } } });
    matched["matchedCSSRules"].as_array_mut().unwrap().push(above);
    done(&mut app, Outcome::Styles { node: 1, matched, box_model });
    assert!(matches!(app.popup, Some(Popup::Styles { cursor: 6, .. })), "stays on the same declaration");
    assert_eq!(app.update(Msg::Tick), [Effect::LoadStyles(1)], "sizes change without any event");
}

#[test]
fn a_reload_keeps_the_selection() {
    let mut app = app();
    let page = || {
        let mut page = document();
        page["root"]["documentURL"] = "http://a/".into();
        Outcome::Document(Ok(page))
    };
    done(&mut app, page());
    keys(&mut app, "jjjs");
    let selector = "html > body > ul".to_string();
    event(&mut app, "DOM.documentUpdated", json!({}));
    assert!(app.popup.is_none());
    let restore = Effect::Restore { root: 9, selector: selector.clone() };
    assert!(done(&mut app, page()).contains(&restore));
    assert_eq!(done(&mut app, Outcome::Restored(None)), []);
    assert_eq!(app.update(Msg::Tick), [restore], "scripts may add it later");
    done(&mut app, Outcome::Restored(Some(4)));
    assert_eq!(app.dom.selected, 4);
    assert!(matches!(app.popup, Some(Popup::Styles { .. })));
    keys(&mut app, "q");
    assert_eq!(app.update(Msg::Tick), []);

    event(&mut app, "DOM.documentUpdated", json!({}));
    done(&mut app, page());
    keys(&mut app, "j");
    done(&mut app, Outcome::Restored(Some(4)));
    assert_eq!(app.dom.selected, 2, "the user has moved on");
}

#[test]
fn another_page_does_not_restore_the_selection() {
    let mut app = app();
    keys(&mut app, "jjj");
    event(&mut app, "DOM.documentUpdated", json!({}));
    let mut page = document();
    page["root"]["documentURL"] = "http://b/".into();
    assert_eq!(done(&mut app, Outcome::Document(Ok(page))), [Effect::Highlight(1)]);
}

/// Chrome은 새 문서에서 노드 번호를 처음부터 다시 쓴다.
#[test]
fn a_reload_never_leaves_an_old_node_number_in_use() {
    let mut app = app();
    keys(&mut app, "e");
    done(&mut app, Outcome::Html { node: 1, result: Ok("<html>".into()) });
    keys(&mut app, "ix");
    event(&mut app, "DOM.documentUpdated", json!({}));
    assert!(app.mode == Mode::Edit && app.status_is_error, "what was typed is kept");
    done(&mut app, Outcome::Document(Ok(document())));
    assert_eq!(keys(&mut app, "<C-s>"), [], "node 1 may be another element now");
    assert_eq!((app.mode, app.prompt.text()), (Mode::Edit, "x<html>"));

    let mut app = self::app();
    keys(&mut app, "jjjv");
    done(&mut app, Outcome::Exported(Ok(Exported::Output("old".into()))));
    event(&mut app, "DOM.documentUpdated", json!({}));
    done(&mut app, Outcome::Document(Ok(document())));
    let refreshes = |effects: &[Effect]| effects.iter().any(|e| matches!(e, Effect::Refresh(_)));
    assert!(!refreshes(&app.update(Msg::Tick)));
    let effects = done(&mut app, Outcome::Restored(Some(7)));
    assert!(effects.contains(&Effect::Refresh(ExportItem::OuterHtml(7))), "{effects:?}");
}

#[test]
fn a_reload_forgets_old_style_sheets() {
    let mut app = app();
    let added = |id: &str| json!({ "header": { "styleSheetId": id, "sourceURL": "http://a/x.css" } });
    event(&mut app, "CSS.styleSheetAdded", added("old"));
    event(&mut app, "Page.frameNavigated", json!({ "frame": { "url": "http://a/" } }));
    event(&mut app, "CSS.styleSheetAdded", added("new"));
    assert_eq!(app.sheets.keys().collect::<Vec<_>>(), ["new"]);
}

#[test]
fn a_page_with_inline_styles_opens_as_html() {
    let mut app = app();
    let header = json!({ "header": { "styleSheetId": "s", "sourceURL": "http://a/" } });
    event(&mut app, "CSS.styleSheetAdded", header);
    keys(&mut app, "4");
    let page = Resource { frame: "t".into(), url: "http://a/".into(), kind: "Document".into(), size: 0 };
    done(&mut app, Outcome::Sources(Ok(vec![page])));
    let effects = keys(&mut app, "<CR>");
    assert!(
        matches!(&effects[..], [Effect::LoadCode(ExportItem::Resource { sheet: None, .. })]),
        "{effects:?}"
    );
}

// --- 디버거 ---

fn script(app: &mut App, id: &str, url: &str) {
    event(
        app,
        "Debugger.scriptParsed",
        json!({ "scriptId": id, "url": url, "startLine": 0, "startColumn": 0 }),
    );
}

fn js_file() -> Resource {
    Resource { frame: "t".into(), url: "http://a/x.js".into(), kind: "Script".into(), size: 1 }
}

/// `x.js`를 열어 둔 화면.
fn with_code(width: u16) -> App {
    let mut app = app();
    app.update(Msg::Resize(width, 24));
    script(&mut app, "7", "http://a/x.js");
    keys(&mut app, "4");
    done(&mut app, Outcome::Sources(Ok(vec![js_file()])));
    let effects = keys(&mut app, "<CR>");
    let [Effect::LoadCode(item)] = &effects[..] else { panic!("{effects:?}") };
    assert!(matches!(item, ExportItem::Resource { script: Some(id), .. } if id == "7"));
    done(
        &mut app,
        Outcome::Code { item: item.clone(), result: Ok("function f() {\n  let a = 1;\n}".into()) },
    );
    app
}

fn pause(app: &mut App, line: usize) -> Vec<Effect> {
    let scope =
        |kind: &str, id: &str| json!({ "type": kind, "object": { "type": "object", "objectId": id } });
    let frame = |id: &str, name: &str, line: usize| {
        json!({ "callFrameId": id, "functionName": name, "location": { "scriptId": "7", "lineNumber": line,
            "columnNumber": 2 }, "scopeChain": [scope("local", id), scope("global", "g")] })
    };
    let frames = json!([frame("top", "f", line), frame("outer", "", 2)]);
    event(app, "Debugger.paused", json!({ "callFrames": frames, "reason": "other", "hitBreakpoints": ["b"] }))
}

fn breakpoint(id: &str, line: usize) -> Breakpoint {
    Breakpoint { id: id.into(), url: "http://a/x.js".into(), line, bound: true, ..Breakpoint::default() }
}

#[test]
fn sets_and_removes_breakpoints() {
    let mut app = with_code(80);
    let wanted = Breakpoint { id: String::new(), bound: false, ..breakpoint("", 1) };
    assert_eq!(keys(&mut app, "jb"), [Effect::SetBreakpoint(wanted)]);
    done(&mut app, Outcome::Breakpoint(Ok(breakpoint("b", 1))));
    assert!(app.status.contains("2번째 줄"), "{}", app.status);
    let effects = done(&mut app, Outcome::Breakpoint(Ok(breakpoint("b2", 1))));
    assert_eq!(effects, [Effect::RemoveBreakpoint("b2".into())], "slid onto an existing breakpoint");
    assert_eq!(press(&mut app, "b", true), [], "a paste must not change breakpoints");

    let effects = keys(&mut app, "Ba > 1<CR>");
    let changed = Breakpoint { id: String::new(), condition: "a > 1".into(), ..breakpoint("", 1) };
    assert_eq!(effects, [Effect::RemoveBreakpoint("b".into()), Effect::SetBreakpoint(changed)]);
    done(&mut app, Outcome::Breakpoint(Ok(breakpoint("c", 1))));
    assert_eq!(keys(&mut app, "b"), [Effect::RemoveBreakpoint("c".into())]);
    assert!(app.debugger.breakpoints.is_empty());

    done(&mut app, Outcome::Breakpoint(Ok(breakpoint("e", 1))));
    assert_eq!(keys(&mut app, "sdd"), [Effect::RemoveBreakpoint("e".into())]);
    assert!(matches!(app.popup, Some(Popup::Code(_))), "an empty panel closes");

    // 다른 탭에 연결해도 중단점은 남는다.
    done(&mut app, Outcome::Breakpoint(Ok(breakpoint("d", 1))));
    app.attach(target("u"));
    let effects = done(&mut app, Outcome::Attached(target("u")));
    let again = Effect::Rebind { breakpoints: vec![breakpoint("d", 1)], resume: None };
    assert_eq!(effects[..2], [Effect::LoadDocument, again]);
    app.notice("연결했습니다");
    done(&mut app, Outcome::Rebound(vec![breakpoint("d", 1)]));
    assert_eq!((app.status.as_str(), app.debugger.breakpoints.len()), ("연결했습니다", 1));
}

#[test]
fn a_pause_shows_the_code_and_variables() {
    let mut app = with_code(80);
    keys(&mut app, "1");
    let effects = pause(&mut app, 1);
    let local = Effect::LoadProperties { object: "top".into(), path: "Local".into() };
    assert!(effects.contains(&local) && app.view == View::Sources, "{effects:?}");
    let item = effects.iter().find_map(|e| match e {
        Effect::LoadCode(item) => Some(item.clone()),
        _ => None,
    });
    let text = "function f() {\n  let a = 1;\n}".to_string();
    done(&mut app, Outcome::Code { item: item.unwrap(), result: Ok(text) });
    assert_eq!((app.code().unwrap().cursor, app.paused_in(app.code().unwrap())), (1, Some((1, 2))));

    let list = vec![Property { name: "a".into(), value: "{b: 1}".into(), object: Some("o".into()) }];
    done(&mut app, Outcome::Properties { object: "top".into(), path: "Local".into(), list: list.clone() });
    done(&mut app, Outcome::Properties { object: "top".into(), path: "Local".into(), list: list.clone() });
    let names = |app: &App| {
        app.debugger.variables.iter().map(|v| (v.depth, v.property.name.clone())).collect::<Vec<_>>()
    };
    let want = [(0, "Local".into()), (1, "a".into()), (0, "Global".into())];
    assert_eq!(names(&app), want, "a repeated answer adds nothing");
    // 제목, 스택 둘, 제목, Local, a
    let effects = keys(&mut app, "sjjjj<CR>");
    assert_eq!(effects, [Effect::LoadProperties { object: "o".into(), path: "Local/a".into() }]);
    assert_eq!(keys(&mut app, "h"), []);
    assert_eq!(names(&app), want);

    // 바깥 함수를 고르면 그 자리의 변수를 받고 코드로 간다.
    let effects = keys(&mut app, "ggjj<CR>");
    assert!(
        effects.contains(&Effect::LoadProperties { object: "outer".into(), path: "Local".into() }),
        "{effects:?}"
    );
    assert_eq!(app.paused_in(app.code().unwrap()), Some((2, 2)));
    assert_eq!(keys(&mut app, "ia<CR>"), [eval_at("outer", "a")]);
}

#[test]
fn steps_and_continues() {
    let mut app = with_code(80);
    assert!(keys(&mut app, "c").is_empty() && app.status_is_error);
    pause(&mut app, 1);
    let step = |step| Effect::Step { session: 0, step };
    assert_eq!(keys(&mut app, "J"), [step(Step::Over)]);
    assert_eq!(keys(&mut app, "J"), [], "one step at a time");
    event(&mut app, "Debugger.resumed", json!({}));
    assert!(app.debugger.paused().is_some(), "the pane does not flicker between steps");
    pause(&mut app, 2);
    assert_eq!(app.code().unwrap().cursor, 2);
    assert_eq!(keys(&mut app, "L"), [step(Step::Into)]);
    event(&mut app, "Debugger.resumed", json!({}));
    app.update(Msg::Tick);
    assert!(app.debugger.paused().is_none() && app.debugger.variables.is_empty());
    pause(&mut app, 1);
    assert_eq!(keys(&mut app, "H"), [step(Step::Out)]);
    pause(&mut app, 1);
    assert_eq!(keys(&mut app, "c"), [step(Step::Continue)]);
    event(&mut app, "Debugger.resumed", json!({}));
    assert!(app.debugger.paused().is_none());

    // 멈춘 채로 새로고침하면 `resumed`가 오지 않는다.
    pause(&mut app, 1);
    event(&mut app, "Runtime.executionContextsCleared", json!({}));
    assert!(app.debugger.paused().is_none());
}

#[test]
fn the_console_works_while_its_own_code_is_paused() {
    let mut app = with_code(80);
    assert_eq!(keys(&mut app, "q2if()<CR>"), [eval("f()")]);
    pause(&mut app, 1);
    assert_eq!((app.view, app.mode, app.running), (View::Sources, Mode::Normal, false));
    assert_eq!(keys(&mut app, "ia<CR>"), [eval_at("top", "a")]);
    done(&mut app, Outcome::Evaluated(Ok(ConsoleEntry::new(Level::Output, "1"))));
    event(&mut app, "Debugger.resumed", json!({}));
    done(&mut app, Outcome::Evaluated(Ok(ConsoleEntry::new(Level::Output, "끝"))));
    assert!(app.console.iter().any(|e| e.text == "1") && app.console.iter().any(|e| e.text == "끝"));
}

#[test]
fn a_pause_does_not_interrupt_typing() {
    let mut app = with_code(80);
    keys(&mut app, "q2iabc");
    pause(&mut app, 1);
    assert_eq!((app.view, app.prompt.text()), (View::Console, "abc"));
    assert!(app.status.contains("x.js:2"), "{}", app.status);
}

// --- 가로채기 ---

fn paused_request(app: &mut App, id: &str, url: &str, method: &str) -> Vec<Effect> {
    let request = json!({ "url": url, "method": method, "headers": { "A": "1" }, "postData": "x" });
    event(
        app,
        "Fetch.requestPaused",
        json!({ "requestId": format!("i{id}"), "networkId": id, "request": request }),
    )
}

#[test]
fn blocks_stops_and_edits_requests() {
    let mut app = app();
    keys(&mut app, "3");
    request(&mut app, "1", "http://a/api?x=1");
    assert_eq!(keys(&mut app, "x"), [Effect::SetRules(vec!["http://a/api\\?x=1".into()])]);
    let block = Effect::Answer { id: "i1".into(), verdict: Verdict::Block };
    assert_eq!(paused_request(&mut app, "1", "http://a/api?x=1", "GET"), [block]);
    assert_eq!(keys(&mut app, "x"), [Effect::SetRules(vec![])]);

    keys(&mut app, "b");
    assert_eq!(paused_request(&mut app, "1", "http://a/api?x=1", "POST"), []);
    assert!(app.intercept.is_held("1") && app.badges().len() == 2);
    assert_eq!(keys(&mut app, "e"), []);
    assert_eq!(app.prompt.text(), "POST http://a/api?x=1\nA: 1\n\nx");
    // 첫 줄 끝에 글자를 더한다.
    let effects = keys(&mut app, "A2<C-s>");
    let changes = intercept::Changes { url: Some("http://a/api?x=12".into()), ..Default::default() };
    assert_eq!(effects, [Effect::Answer { id: "i1".into(), verdict: Verdict::Continue(changes) }]);

    paused_request(&mut app, "1", "http://a/api?x=1", "GET");
    let pass = Verdict::Continue(Default::default());
    assert_eq!(keys(&mut app, "c"), [Effect::Answer { id: "i1".into(), verdict: pass.clone() }]);
    paused_request(&mut app, "1", "http://a/api?x=1", "GET");
    assert_eq!(keys(&mut app, "dd"), [Effect::Answer { id: "i1".into(), verdict: Verdict::Block }]);
    paused_request(&mut app, "1", "http://a/api?x=1", "GET");
    event(&mut app, "Network.loadingFailed", json!({ "requestId": "1", "timestamp": 2.0, "errorText": "x" }));
    assert!(app.intercept.held.is_empty(), "the page gave up");
    let other = paused_request(&mut app, "9", "http://a/other", "GET");
    assert_eq!(other, [Effect::Answer { id: "i9".into(), verdict: pass }], "never leaves a request hanging");
}

#[test]
fn replaces_responses() {
    let mut app = app();
    keys(&mut app, "3");
    request(&mut app, "1", "http://a/api#x");
    finish(&mut app, "1");
    let effects = keys(&mut app, "e");
    let [Effect::LoadAnswer(entry)] = &effects[..] else { panic!("{effects:?}") };
    let text = intercept::answer_text(entry, "{\"a\":1}");
    assert_eq!(text, "200\nX-A: 1\n\n{\n  \"a\": 1\n}");
    done(&mut app, Outcome::Answer { url: "http://a/api".into(), result: Ok(text) });
    let effects = keys(&mut app, "A<BS>4<C-s>");
    assert_eq!(effects, [Effect::SetRules(vec!["http://a/api".into()])]);
    let effects = paused_request(&mut app, "1", "http://a/api", "GET");
    let [Effect::Answer { verdict: Verdict::Answer(answer), .. }] = &effects[..] else {
        panic!("{effects:?}")
    };
    assert_eq!((answer.status, answer.headers.len()), (204, 1));
    let effects = paused_request(&mut app, "1", "http://a/api", "OPTIONS");
    assert!(matches!(&effects[..], [Effect::Answer { verdict: Verdict::Continue(_), .. }]));
    assert!(keys(&mut app, "e").is_empty() && app.prompt.text().starts_with("204"), "edits its own rule");
    keys(&mut app, ":q<CR>");

    // 아직 응답이 없는 주소에도 답을 만들 수 있다.
    request(&mut app, "2", "http://a/new");
    keys(&mut app, "Ge");
    assert!(app.prompt.text().starts_with("200\ncontent-type: application/json"), "{}", app.prompt.text());
}

#[test]
fn manages_rules() {
    let mut app = app();
    keys(&mut app, "3s");
    assert!(keys(&mut app, "dd").is_empty() && app.status_is_error);
    keys(&mut app, "a<BS><BS><BS><BS><BS>nope<CR>");
    assert!(app.mode == Mode::Edit && app.status_is_error, "keeps what was typed");
    keys(&mut app, "<C-c>");
    assert_eq!(keys(&mut app, "a/ads/<CR>"), [Effect::SetRules(vec!["*/ads/*".into()])]);
    assert_eq!(keys(&mut app, " "), [Effect::SetRules(vec![])]);
    assert_eq!(keys(&mut app, "<CR><CR>"), [Effect::SetRules(vec!["*/ads/*".into()])]);
    assert_eq!(press(&mut app, "dd", true), []);
    assert_eq!(keys(&mut app, "dd"), [Effect::SetRules(vec![])]);
}

#[test]
fn edits_files_through_rules() {
    let mut app = with_code(80);
    assert_eq!(keys(&mut app, "je"), []);
    assert_eq!(app.prompt.cursor(), 15, "starts where the reader was");
    assert_eq!(keys(&mut app, "i//<C-s>"), [Effect::SetRules(vec!["http://a/x.js".into()])]);
    assert!(app.code().unwrap().text.contains("\n//  let") && app.status.contains('r'));
    let effects = paused_request(&mut app, "1", "http://a/x.js", "GET");
    let [Effect::Answer { verdict: Verdict::Answer(answer), .. }] = &effects[..] else {
        panic!("{effects:?}")
    };
    assert!(answer.body.contains("//  let") && answer.headers[0].1.starts_with("text/javascript"));
    let effects = keys(&mut app, "q<CR>");
    assert!(
        matches!(&effects[..], [Effect::LoadCode(ExportItem::Resource { edited: Some(_), .. })]),
        "{effects:?}"
    );
    assert_eq!(keys(&mut app, "dd"), [Effect::SetRules(vec![])]);
}

#[test]
fn settings_survive_a_new_tab() {
    let mut app = app();
    assert!(matches!(&keys(&mut app, ":throttle 3g<CR>")[..], [Effect::Throttle(Some(_))]));
    assert!(
        matches!(&keys(&mut app, ":device 800x600<CR>")[..], [Effect::Emulate(Some(d))] if d.width == 800)
    );
    assert!(keys(&mut app, ":device 1x<CR>").is_empty() && app.status_is_error);
    assert_eq!(app.badges(), ["3g", "800x600"]);
    app.attach(target("u"));
    assert_eq!(done(&mut app, Outcome::Attached(target("u"))).len(), 3);
    assert_eq!(keys(&mut app, ":throttle off<CR>"), [Effect::Throttle(None)]);
    assert_eq!(app.badges(), ["800x600"]);
}

#[test]
fn shows_socket_messages() {
    let mut app = app();
    event(&mut app, "Network.webSocketCreated", json!({ "requestId": "w", "url": "ws://a/" }));
    keys(&mut app, "3<CR>");
    for (method, text) in [("webSocketFrameSent", "안녕"), ("webSocketFrameReceived", "응")] {
        let frame = json!({ "opcode": 1, "payloadData": text });
        event(
            &mut app,
            &format!("Network.{method}"),
            json!({ "requestId": "w", "timestamp": 1.0, "response": frame }),
        );
    }
    let shown = pager(&app).lines.join("\n");
    assert!(shown.contains("↑ 안녕\n↓ 응"), "{shown}");
    assert_eq!(keys(&mut app, "yy"), export(ExportItem::Text("안녕\n응".into())));
}

// --- 자동 완성 ---

/// 자동 완성까지 모든 효과를 돌려준다.
fn type_key(app: &mut App, code: KeyCode) -> Vec<Effect> {
    app.update(Msg::Key { key: KeyEvent::from(code), burst: false })
}

fn names(list: &[(&str, usize)]) -> Vec<Name> {
    list.iter().map(|(name, group)| (name.to_string(), *group)).collect()
}

fn completed(app: &mut App, base: Option<String>, names: Vec<Name>) {
    let serial = app.completer.serial;
    done(app, Outcome::Completions { serial, base, names: Some(names) });
}

fn items(app: &App) -> Vec<&str> {
    app.completion().map_or(vec![], |c| c.items.iter().map(String::as_str).collect())
}

#[test]
fn completes_names() {
    let mut app = app();
    keys(&mut app, "i");
    assert_eq!(
        type_key(&mut app, KeyCode::Char('d')),
        [Effect::Complete { serial: app.completer.serial, base: None, place: Place::Top }]
    );
    assert_eq!(type_key(&mut app, KeyCode::Char('o')), [], "asks only once");
    let list = names(&[("dog", 0), ("document", 1), ("DOMRect", 1), ("x-y", 1), ("0", 1)]);
    completed(&mut app, None, list);
    assert_eq!(items(&app), ["document", "dog"]);
    keys(&mut app, "mr");
    assert_eq!(items(&app), ["DOMRect"], "case does not matter when nothing else fits");
    keys(&mut app, "<BS><BS>");
    keys(&mut app, "<Tab>");
    assert_eq!((app.prompt.text(), items(&app).len()), ("document", 0));

    let effects = type_key(&mut app, KeyCode::Char('.'));
    assert_eq!(
        effects,
        [Effect::Complete { serial: app.completer.serial, base: Some("document".into()), place: Place::Top }]
    );
    let list = names(&[("body", 2), ("location", 1), ("_x", 1), ("toString", 21)]);
    completed(&mut app, Some("document".into()), list);
    assert_eq!(items(&app), ["location", "body"], "own names first, no noise");
    keys(&mut app, "bo");
    assert_eq!(items(&app), ["body"]);
    keys(&mut app, "dy");
    assert!(items(&app).is_empty(), "nothing left to complete");

    // 직접 고르기 전에는 Enter가 실행이다.
    keys(&mut app, "<BS>");
    assert_eq!(items(&app), ["body"]);
    assert_eq!(keys(&mut app, "<CR>"), [eval("document.bod")]);
}

#[test]
fn chooses_completions_without_losing_history() {
    let mut app = app();
    keys(&mut app, "ia1<CR>");
    done(&mut app, Outcome::Evaluated(Ok(ConsoleEntry::new(Level::Output, "1"))));
    keys(&mut app, "b");
    completed(&mut app, None, names(&[("b1", 0), ("b2", 0), ("b3", 0)]));
    keys(&mut app, "<Down><Down><Down><Up><CR>");
    assert_eq!(app.prompt.text(), "b2");
    keys(&mut app, "<BS>");
    keys(&mut app, "<Up>");
    assert_eq!((app.prompt.text(), items(&app).len()), ("a1", 0), "Up still recalls history");
    keys(&mut app, "<Down>");
    assert_eq!(app.prompt.text(), "b");
    press(&mut app, "b1", true);
    assert!(items(&app).is_empty(), "a paste shows nothing");
    keys(&mut app, "<Esc>");
    assert_eq!(app.mode, Mode::Normal);
}

#[test]
fn completion_survives_a_loading_page() {
    let mut app = app();
    keys(&mut app, "ido");
    let asks = |effects: &[Effect]| matches!(effects, [Effect::Complete { base: None, .. }]);
    let serial = app.completer.serial;
    assert!(asks(&done(&mut app, Outcome::Completions { serial, base: None, names: None })));
    event(&mut app, "Runtime.executionContextsCleared", json!({}));
    let late = Outcome::Completions { serial, base: None, names: Some(names(&[("dog", 0)])) };
    assert!(asks(&done(&mut app, late)), "the old document's names are useless");
    completed(&mut app, None, names(&[("done", 0)]));
    assert_eq!(items(&app), ["done"]);
    app.completer.forget();
    for _ in 0..20 {
        let serial = app.completer.serial;
        done(&mut app, Outcome::Completions { serial, base: None, names: None });
    }
    let serial = app.completer.serial;
    assert_eq!(done(&mut app, Outcome::Completions { serial, base: None, names: None }), [], "gives up");
}

#[test]
fn never_runs_local_commands_to_complete() {
    let mut app = app();
    keys(&mut app, "i");
    completed(&mut app, None, vec![]);
    for c in "sh`ls`.a".chars() {
        let effects = type_key(&mut app, KeyCode::Char(c));
        let bases = effects.iter().filter(|e| matches!(e, Effect::Complete { base: Some(_), .. }));
        assert_eq!(bases.count(), 0);
    }
}

// --- 실행할 곳 ---

fn context(app: &mut App, session: u64, id: u64, frame: Option<&str>) {
    let data = frame.map_or(Value::Null, |f| json!({ "isDefault": true, "frameId": f }));
    let params = json!({ "context": { "id": id, "auxData": data }, "session": session });
    event(app, "Runtime.executionContextCreated", params);
}

#[test]
fn runs_js_in_iframes_and_workers() {
    let mut app = app();
    context(&mut app, 0, 1, Some("t"));
    keys(&mut app, "2s");
    assert!(app.popup.is_none() && app.status_is_error, "only the page itself");
    event(
        &mut app,
        "Page.frameNavigated",
        json!({ "frame": { "id": "F", "parentId": "t", "url": "http://a/in" } }),
    );
    context(&mut app, 0, 2, Some("F"));
    let info = json!({ "type": "worker", "targetId": "W", "url": "http://a/w.js", "title": "셈" });
    event(&mut app, "Target.attached", json!({ "session": 3, "targetInfo": info }));
    context(&mut app, 3, 1, None);
    let shown: Vec<_> = app.spots().into_iter().map(|(_, name)| name).collect();
    assert_eq!(shown, ["페이지", "iframe http://a/in", "워커 셈"]);

    keys(&mut app, "sj<CR>");
    assert_eq!((app.mode, app.place_name().as_deref()), (Mode::Insert, Some("iframe in")));
    let at = |session, id| Effect::Eval { source: "x".into(), place: Place::Context { session, id } };
    assert_eq!(keys(&mut app, "x<CR>"), [at(0, 2)]);
    done(&mut app, Outcome::Evaluated(Ok(ConsoleEntry::new(Level::Output, "1"))));
    // iframe이 새로고침되면 같은 iframe의 새 문서에서 실행한다.
    event(&mut app, "Runtime.executionContextDestroyed", json!({ "executionContextId": 2 }));
    assert_eq!(keys(&mut app, "x<CR>"), [], "never falls back silently");
    assert!(app.status_is_error && app.prompt.text() == "x");
    keys(&mut app, "<Esc>sjj<CR><CR>");
    let log = json!({ "entry": { "source": "worker", "workerId": "W", "level": "info", "text": "두 번" } });
    event(&mut app, "Log.entryAdded", log);
    assert!(app.console.iter().all(|e| e.text != "두 번"), "the worker already said it");
    event(&mut app, "DOM.frameGone", json!({ "frameId": "W", "session": 3 }));
    assert_eq!(app.spots().len(), 1);
}

// --- 소스맵 ---

const MAP: &str =
    r#"{"version":3,"sources":["app.ts"],"sourcesContent":["a\nb\nc\nd"],"mappings":"AAAA;AAEA;A;AACA"}"#;

/// 번들의 0, 1, 3번째 줄이 원본의 0, 2, 3번째 줄이다. 2번째 줄은 번들러가 넣었다.
fn bundled() -> App {
    let mut app = app();
    let params = json!({ "scriptId": "7", "url": "http://a/x.js", "startLine": 0, "startColumn": 0, "sourceMapURL": "x.js.map" });
    let effects = event(&mut app, "Debugger.scriptParsed", params);
    let load = Effect::LoadMap { script: "7".into(), url: "http://a/x.js".into(), map: "x.js.map".into() };
    assert_eq!(effects, [load]);
    let map = SourceMap::parse(MAP, "http://a/x.js.map").map(Arc::new);
    done(&mut app, Outcome::Map { script: "7".into(), map });
    keys(&mut app, "4");
    done(&mut app, Outcome::Sources(Ok(vec![js_file()])));
    app
}

#[test]
fn debugs_original_sources() {
    let mut app = bundled();
    let urls: Vec<_> = app.sources.iter().map(|r| (r.kind.as_str(), r.url.as_str())).collect();
    assert_eq!(urls, [("Source", "http://a/app.ts"), ("Script", "http://a/x.js")]);
    let effects = keys(&mut app, "<CR>");
    let [Effect::LoadCode(item @ ExportItem::Original { text: Some(text), .. })] = &effects[..] else {
        panic!("{effects:?}")
    };
    done(&mut app, Outcome::Code { item: item.clone(), result: Ok(text.to_string()) });
    assert!(keys(&mut app, "e").is_empty() && app.status_is_error, "originals are read only");

    // 코드가 없는 1번째 줄에 걸면 2번째 줄로 밀린다.
    let effects = keys(&mut app, "jb");
    let [Effect::SetBreakpoint(wanted)] = &effects[..] else { panic!("{effects:?}") };
    let spot = debug::Spot { url: "http://a/x.js".into(), line: 1, column: 0 };
    assert_eq!(wanted.bundled, Some(spot));
    let set = Breakpoint { id: "b".into(), bound: true, landed: Some((1, 0)), ..wanted.clone() };
    assert_eq!(done(&mut app, Outcome::Breakpoint(Ok(set))), [Effect::WaitForMaps(true)]);
    assert_eq!(app.debugger.breakpoints[0].line, 2);

    pause(&mut app, 1);
    assert_eq!((app.paused_in(app.code().unwrap()), app.code().unwrap().cursor), (Some((2, 0)), 2));
    assert!(app.badges()[0].contains("app.ts:3"), "{:?}", app.badges());

    // 번들러가 넣은 줄은 지나친다.
    let over = || Effect::Step { session: 0, step: Step::Over };
    assert_eq!(keys(&mut app, "J"), [over()]);
    event(&mut app, "Debugger.resumed", json!({}));
    let frame = |line: usize| {
        let at = json!({ "scriptId": "7", "lineNumber": line, "columnNumber": 0 });
        let frame = json!({ "callFrameId": "c", "functionName": "f", "location": at, "scopeChain": [] });
        json!({ "callFrames": [frame, frame], "reason": "other" })
    };
    assert_eq!(event(&mut app, "Debugger.paused", frame(2)), [over()]);
    event(&mut app, "Debugger.resumed", json!({}));
    event(&mut app, "Debugger.paused", frame(3));
    assert_eq!(app.paused_in(app.code().unwrap()), Some((3, 0)));
}

#[test]
fn moves_breakpoints_when_the_bundle_changes() {
    let mut app = bundled();
    let spot = |url: &str, line| Some(debug::Spot { url: url.into(), line, column: 0 });
    let set =
        Breakpoint { url: "http://a/app.ts".into(), bundled: spot("http://a/x.js", 1), ..breakpoint("b", 2) };
    done(&mut app, Outcome::Breakpoint(Ok(set)));
    // 새로고침했더니 파일 이름이 달라졌다. 실행하기 전에 멈춰서 소스맵을 기다린다.
    event(&mut app, "Runtime.executionContextsCleared", json!({}));
    let params = json!({ "scriptId": "9", "url": "http://a/y.js", "startLine": 0, "startColumn": 0, "sourceMapURL": "y.map" });
    event(&mut app, "Debugger.scriptParsed", params);
    let wait = json!({ "reason": "instrumentation", "data": { "scriptId": "9" }, "callFrames": [] });
    assert_eq!(event(&mut app, "Debugger.paused", wait.clone()), []);
    assert!(app.debugger.paused().is_none(), "nothing to show yet");
    let map = SourceMap::parse(MAP, "http://a/y.map").map(Arc::new);
    let effects = done(&mut app, Outcome::Map { script: "9".into(), map });
    let [Effect::RemoveBreakpoint(old), Effect::Rebind { breakpoints, resume: Some(0) }] = &effects[..]
    else {
        panic!("{effects:?}")
    };
    assert_eq!((old.as_str(), &breakpoints[0].bundled), ("b", &spot("http://a/y.js", 1)));

    // 소스맵을 받지 못해도 페이지를 세워 두지 않는다.
    event(&mut app, "Debugger.paused", wait.clone());
    let effects = event(
        &mut app,
        "Debugger.paused",
        json!({ "reason": "instrumentation", "data": { "scriptId": "?" } }),
    );
    assert_eq!(effects, [Effect::Rebind { breakpoints: vec![], resume: Some(0) }]);
}

#[test]
fn logs_and_stacks_point_at_the_original() {
    let mut app = bundled();
    let frame = json!({ "scriptId": "7", "url": "http://a/x.js", "lineNumber": 1, "columnNumber": 0 });
    let text = "Error\n    at f (http://a/x.js:2:1)\n    at http://a/other.js:2:1";
    let args = json!([{ "type": "string", "value": text }]);
    event(
        &mut app,
        "Runtime.consoleAPICalled",
        json!({ "type": "error", "args": args, "stackTrace": { "callFrames": [frame] } }),
    );
    let entry = app.console.iter().last().unwrap();
    assert_eq!((entry.source.as_str(), app.log_source(entry)), ("x.js:2", "app.ts:3".into()));
    keys(&mut app, "2<CR>");
    assert_eq!(pager(&app).text, "Error\n    at f (http://a/app.ts:3:1)\n    at http://a/other.js:2:1");
}

// --- Vim ---

#[test]
fn moves_like_vim_in_lists() {
    let mut app = app();
    for n in 0..100 {
        log(&mut app, &n.to_string());
    }
    keys(&mut app, "2gg");
    let page = app.page();
    app.update(Msg::Key { key: KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL), burst: false });
    assert_eq!(app.cursor(), page);
    keys(&mut app, ":50<CR>");
    assert_eq!(app.cursor(), 49);
    keys(&mut app, "zt");
    assert_eq!(app.offset(), 49);
    keys(&mut app, "zz");
    assert_eq!(app.offset(), 49 - page / 2);
    keys(&mut app, "gt");
    assert_eq!(app.view, View::Network);
    keys(&mut app, "gT");
    assert_eq!(app.view, View::Console);
    // `:`와 `/`도 이전 입력을 기억한다.
    keys(&mut app, "/9<CR>:<Up>");
    assert_eq!(app.prompt.text(), "50");
    let escape = KeyEvent::new(KeyCode::Char('['), KeyModifiers::CONTROL);
    app.update(Msg::Key { key: escape, burst: false });
    assert_eq!(app.mode, Mode::Normal);
    keys(&mut app, "/<Up>");
    assert_eq!(app.prompt.text(), "9");
}
