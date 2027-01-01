//! `App`을 그린다. 상태는 바꾸지 않는다.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::code::Code;
use crate::app::complete::SHOWN;
use crate::app::console::{self, ConsoleEntry, Level};
use crate::app::debug::{Breakpoint, DebugRow};
use crate::app::dom::{Fold, Row};
use crate::app::intercept::{Reply, Rule};
use crate::app::network::{self, RequestEntry, Status};
use crate::app::panels::{MetricRow, Rating, Resource, StorageRow};
use crate::app::popup::Popup;
use crate::app::styles::{StyleKind, StyleLine};
use crate::app::{App, Mode};
use crate::input::keys::View;
use crate::text::{clean, human_size, origin, readable_url};

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    if area.is_empty() {
        return;
    }
    let line = |y: u16| Rect { y, height: 1, ..area };
    let last = area.height - 1;
    if area.height > 1 {
        f.render_widget(header(app, area.width.into()), line(0));
    }
    let pane = app.pane_width().filter(|w| w + 20 < area.width).unwrap_or(0);
    let width = area.width - pane;
    let mut rows = bars(app, width.into());
    rows.extend(body(app, width.into(), usize::from(last.saturating_sub(1)).saturating_sub(rows.len())));
    for (y, row) in (1..last).zip(rows) {
        f.render_widget(row, Rect { width, ..line(y) });
    }
    if pane > 0 {
        let inner = usize::from(pane) - 2;
        let rows = if app.view == View::Sources { debug(app, inner) } else { styles(app, inner) };
        for y in 1..last {
            let mut row = rows.get(usize::from(y) - 1).cloned().unwrap_or_default();
            row.spans.insert(0, "│ ".dim());
            f.render_widget(row, Rect { x: width, width: pane, ..line(y) });
        }
    }
    if let Some(editor) = app.editor() {
        let (row, column) = editor.cursor;
        let (status, command) = editor_status(app, area.width.into());
        f.render_widget(status, line(last));
        if let Some(x) = command {
            f.set_cursor_position(Position::new(x, last));
            return;
        }
        let y = (row - editor.top + 1).min(usize::from(last)) as u16;
        f.set_cursor_position(Position::new((column as u16).min(area.width - 1), y));
        return;
    }
    if app.mode == Mode::Normal {
        f.render_widget(status(app, area.width.into()), line(last));
        return;
    }
    let (prompt, cursor) = prompt(app, area.width.into());
    f.render_widget(prompt, line(last));
    completions(f, app, last);
    f.set_cursor_position(Position::new(cursor.min(area.width - 1), last));
    if last > 1 && !app.status.is_empty() {
        f.render_widget(
            Line::from(fit(&app.status, area.width.into())).style(status_style(app).reversed()),
            line(last - 1),
        );
    }
}

/// 터미널마다 폭을 다르게 계산하는 글자가 있는지. 이런 화면은 일부만 고쳐 그리면 글자가 남는다.
pub fn has_unstable_width(buffer: &Buffer) -> bool {
    buffer.content.iter().any(|cell| {
        let mut chars = cell.symbol().chars();
        let first = chars.next().unwrap_or(' ');
        chars.next().is_some() || matches!(first, '\u{590}'..='\u{10ff}' | '\u{1f000}'..)
    })
}

fn header(app: &App, width: usize) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (n, view) in View::ALL.into_iter().enumerate() {
        // 좁으면 다른 탭의 이름을 줄여 주소가 보일 자리를 남긴다.
        let name = if width < 120 && view != app.view { &view.name()[..3] } else { view.name() };
        let name = format!("{} {name}", n + 1);
        let style = if view == app.view { Style::new().bold().underlined() } else { Style::new().dim() };
        spans.extend([Span::styled(name, style), Span::raw("  ")]);
    }
    let (right, style) = match (&app.popup, &app.target) {
        (Some(Popup::Tabs { targets, cursor, .. }), _) => {
            let place = format!("{}/{}", cursor + 1, targets.len());
            (format!("{place}  / 검색  Enter 연결  Esc 닫기"), Style::new().yellow())
        }
        (Some(Popup::Request { pager, .. } | Popup::Output { pager }), _) => {
            let shown = (pager.scroll + app.page()).min(pager.lines.len());
            (format!("Esc로 닫기  {shown}/{}줄", pager.lines.len()), Style::new().yellow())
        }
        (Some(Popup::Styles { cursor, .. }), _) => {
            let place = format!("{}/{}", cursor + 1, app.styles_all.len());
            (format!("Styles  Esc 닫기  {place}"), Style::new().yellow())
        }
        (Some(Popup::Code(code)), _) => {
            let place = format!("{}/{}줄", code.place().0 + 1, code.rows.last().map_or(1, |r| r.line + 1));
            (format!("{}  {place}", file_name(&code.url)), Style::new().yellow())
        }
        (Some(Popup::Debug { .. }), _) => ("디버거  Esc 닫기".into(), Style::new().yellow()),
        (Some(Popup::Places { .. }), _) => ("JS를 실행할 곳  Esc 닫기".into(), Style::new().yellow()),
        (Some(Popup::Rules { .. }), _) => ("가로채기 규칙  Esc 닫기".into(), Style::new().yellow()),
        (None, Some(target)) => (readable_url(&target.url), Style::new().cyan()),
        (None, None) => ("연결 안 됨".into(), Style::new().red()),
    };
    let badges = app.badges();
    if !badges.is_empty() {
        let used: usize = spans.iter().map(|s| s.content.width()).sum();
        let text = fit(&badges.join(" · "), width.saturating_sub(used + 1));
        spans.extend([text.red().bold(), Span::raw("  ")]);
    }
    split(spans, Span::styled(right, style), width)
}

fn status(app: &App, width: usize) -> Line<'static> {
    let mut spans = vec![Span::styled(" NORMAL ", Style::new().reversed().bold()), Span::raw(" ")];
    if !app.status.is_empty() {
        spans.push(Span::styled(fit(&app.status, width.saturating_sub(9)), status_style(app)));
    } else if app.running {
        spans.push("실행하는 중입니다. Ctrl-c로 취소".yellow());
    }
    let right = match (app.pending_key(), app.search()) {
        (Some(key), _) => key.to_string(),
        (None, Some(search)) => {
            // DOM 검색은 앞에서부터 1000개까지만 가져온다.
            let more = if app.popup.is_none() && app.view == View::Elements && search.total == 1000 {
                "+"
            } else {
                ""
            };
            format!("/{}  {}/{}{more}", search.query, search.current, search.total)
        }
        (None, None) => {
            if app.status.is_empty() && !app.running {
                spans.push(fit(hint(app), width.saturating_sub(9)).dim());
            }
            return Line::from(spans);
        }
    };
    split(spans, Span::raw(right), width)
}

/// 지금 쓸 수 있는 키.
fn hint(app: &App) -> &'static str {
    match (&app.popup, app.view) {
        (Some(Popup::Styles { .. }), _) => {
            "Enter 고치기  a 추가  o 새 규칙  Space 끄기  dd 삭제  Ctrl-a/x 숫자±"
        }
        (Some(Popup::Code(_)), _) if app.debugger.paused().is_some() => {
            "c 계속  J 다음 줄  L 안으로  H 밖으로  s 변수  i 콘솔  b 중단점"
        }
        (Some(Popup::Code(_)), _) => "b 중단점  B 조건  e 고치기  s 중단점 목록  / 검색  Esc 닫기",
        (Some(Popup::Debug { .. }), _) => "Enter 펼치기·이동  dd 중단점 삭제  c 계속  J 다음 줄  s 코드로",
        (Some(Popup::Places { .. }), _) => "Enter 고르기  Esc 닫기",
        (Some(Popup::Rules { .. }), _) => "Enter 고치기  a 추가  Space 켜고 끄기  dd 삭제  Esc 닫기",
        (Some(Popup::Request { .. }), _) => "j/k 이동  e 응답 고치기  b 멈추기  x 막기  yy 복사  Esc 닫기",
        (Some(Popup::Output { .. }), _) => "j/k 이동  / 검색  yy 복사  Esc 닫기",
        (Some(Popup::Tabs { .. }), _) => "",
        (None, _) if app.target.is_none() => ":tabs 탭 고르기  ? 도움말",
        (None, View::Elements) => "s 스타일  e HTML 고치기  v 전체 보기  dd 삭제  u 되돌리기  ? 도움말",
        (None, View::Console) => "i JS 입력  Enter 전체 보기  f 필터  s 실행할 곳  yy 복사  ? 도움말",
        (None, View::Network) => "Enter 상세  e 응답 고치기  b 멈추기  x 막기  s 규칙  f 필터  ? 도움말",
        (None, View::Sources) => "Enter 열기  e 고치기  s 디버거  / 검색  yy 복사  ? 도움말",
        (None, View::Application) => "Enter 값 보기  e 고치기  a 추가  dd 삭제  ? 도움말",
        (None, View::Performance) => "r 새로고침  ? 도움말",
    }
}

/// 편집기의 아래쪽 줄과, `:`이나 `/`를 입력하는 중이면 커서의 열.
fn editor_status(app: &App, width: usize) -> (Line<'static>, Option<u16>) {
    let Some(vim) = app.vim() else { return (Line::default(), None) };
    if let Some((sign, command)) = &vim.command {
        let text = fit(&clean(command.text()), width.saturating_sub(2));
        let cursor = 1 + clean(&command.text()[..command.cursor()]).width();
        return (Line::from(format!("{sign}{text}")), Some(cursor.min(width.saturating_sub(1)) as u16));
    }
    let (name, hint) = match vim.inserting {
        true => (" INSERT ", "Esc 노멀 모드  Ctrl-s 적용"),
        false => (" NORMAL ", "i 입력  :w 적용  :q 닫기  :q! 버리고 닫기  u 되돌리기"),
    };
    let spans = vec![
        Span::styled(name, Style::new().reversed().bold()),
        Span::raw(" "),
        match app.status.is_empty() {
            true => hint.dim(),
            false => Span::styled(fit(&app.status, width.saturating_sub(18)), status_style(app)),
        },
    ];
    (split(spans, Span::raw(vim.pending()), width), None)
}

fn status_style(app: &App) -> Style {
    if app.status_is_error { Style::new().red() } else { Style::new().green() }
}

/// 입력 줄 바로 위, 바꿀 글자에 맞춰 뜨는 작은 목록.
fn completions(f: &mut Frame, app: &App, bottom: u16) {
    let Some(shown) = app.completion() else { return };
    let area = f.area();
    let height = shown.items.len().min(SHOWN).min(usize::from(bottom.saturating_sub(1)));
    if height == 0 || area.width < 12 {
        return;
    }
    let top = (shown.at + 1).saturating_sub(height);
    let rows = &shown.items[top..top + height];
    let width = rows.iter().map(|r| r.width()).max().unwrap_or(0).min(40) + 2;
    let width = (width as u16).min(area.width);
    let (_, cursor) = prompt(app, area.width.into());
    let typed = app.prompt.text()[shown.start..app.prompt.cursor()].width() as u16;
    let x = cursor.saturating_sub(typed + 1).min(area.width - width);
    for (n, item) in rows.iter().enumerate() {
        let style = match top + n == shown.at {
            true => Style::new().black().on_cyan(),
            false => Style::new().white().on_dark_gray(),
        };
        let text = fit(item, usize::from(width) - 2);
        let text = format!(" {text}{} ", " ".repeat(usize::from(width) - 2 - text.width()));
        let y = bottom - (height - n) as u16;
        f.render_widget(Line::styled(text, style), Rect { x, y, width, height: 1 });
    }
}

/// 입력 줄과 커서의 열. 커서가 보이도록 앞부분을 잘라 낸다.
fn prompt(app: &App, width: usize) -> (Line<'static>, u16) {
    let (name, sign) = match app.mode {
        Mode::Insert => (" INSERT ", " › "),
        Mode::Search => (" SEARCH ", " /"),
        Mode::Edit => (app.edit_name(), " "),
        _ => (" COMMAND ", " :"),
    };
    // 페이지가 아닌 곳에서 실행할 때는 어디인지 늘 보여 준다.
    let place = app.place_name().filter(|_| app.mode == Mode::Insert);
    let sign = place.map_or(sign.to_string(), |p| format!(" {}{sign}", fit(&p, width / 3)));
    let start = name.width() + sign.width();
    let (before, after) = app.prompt.text().split_at(app.prompt.cursor());
    let mut before = clean(before);
    let room = width.saturating_sub(start + 1);
    let mut hidden = before.width().saturating_sub(room);
    while hidden > 0 && !before.is_empty() {
        hidden = hidden.saturating_sub(before.remove(0).width().unwrap_or(0));
    }
    let cursor = start + before.width();
    let line = Line::from(vec![
        Span::styled(name, Style::new().reversed().bold()),
        Span::styled(sign, Style::new().cyan()),
        Span::raw(before + &fit(after, width.saturating_sub(cursor))),
    ]);
    (line, cursor as u16)
}

fn body(app: &App, width: usize, height: usize) -> Vec<Line<'static>> {
    if let Some(editor) = app.editor() {
        let rows = editor.rows.into_iter().skip(editor.top).take(height);
        return rows.map(|r| Line::raw(clean(r))).collect();
    }
    match &app.popup {
        Some(Popup::Tabs { targets, cursor, .. }) => {
            let top = (cursor + 1).saturating_sub(height);
            let row = |(n, target): (usize, &crate::cdp::browser::Target)| {
                let text = format!("{}  {}", target.title, target.url);
                let text = fit(text.trim_start(), width.saturating_sub(2));
                selectable(vec![Span::raw(text)], n == *cursor)
            };
            return targets.iter().enumerate().skip(top).take(height).map(row).collect();
        }
        Some(Popup::Request { pager, .. } | Popup::Output { pager }) => {
            let row = |(n, line): (usize, &String)| {
                let style = if line.starts_with("── ") { Style::new().cyan() } else { Style::new() };
                Line::styled(line.clone(), if pager.hit == Some(n) { style.reversed() } else { style })
            };
            return pager.lines.iter().enumerate().skip(pager.scroll).take(height).map(row).collect();
        }
        Some(Popup::Styles { .. }) if app.pane_width().is_none() => return styles(app, width),
        Some(Popup::Debug { .. }) if app.pane_width().is_none() => return debug(app, width),
        Some(Popup::Code(_) | Popup::Debug { .. }) if app.code().is_some() => {
            return app.code().map(|c| code(app, c, height)).unwrap_or_default();
        }
        Some(Popup::Places { cursor }) => {
            let top = (cursor + 1).saturating_sub(height);
            let row = |(n, (_, name)): (usize, (_, String))| {
                selectable(vec![Span::raw(fit(&name, width.saturating_sub(2)))], n == *cursor)
            };
            return app.spots().into_iter().enumerate().skip(top).take(height).map(row).collect();
        }
        Some(Popup::Rules { cursor, top }) => return rules(app, *cursor, *top, width, height),
        Some(Popup::Styles { .. } | Popup::Code(_) | Popup::Debug { .. }) | None => {}
    }

    let (cursor, offset) = (app.cursor(), app.offset());
    let width = width.saturating_sub(2);
    let numbered = |n: usize, spans| {
        let line = selectable(spans, offset + n == cursor);
        // 키가 스타일 화면으로 가는 동안에는 `>`만 남긴다.
        if app.popup.is_none() { line } else { line.style(Style::new()) }
    };
    let lines: Vec<_> = match app.view {
        View::Elements => {
            let rows = app.dom.rows();
            // 깊은 노드에서도 커서가 있는 행이 화면 왼쪽에서 시작하게 당긴다.
            let shift = rows.get(cursor).map_or(0, |r| (r.depth * 2).saturating_sub(width / 4));
            let rows = rows.iter().skip(offset).take(height).enumerate();
            rows.map(|(n, r)| numbered(n, element(r, shift, width))).collect()
        }
        View::Console => {
            let visible = app.visible(View::Console);
            let entries =
                visible.iter().skip(offset).take(height).filter_map(|n| app.console.get(*n)).enumerate();
            entries.map(|(n, e)| numbered(n, log_entry(e, &app.log_source(e), width))).collect()
        }
        View::Network => {
            let visible = app.visible(View::Network);
            let get = |n: &usize| app.network.entries().get(*n);
            let entries = visible.iter().skip(offset).take(height).filter_map(get).enumerate();
            let wide = width + 2 >= WATERFALL_FROM;
            let all = || visible.iter().filter_map(get);
            let start = all().map(|r| r.started).fold(f64::MAX, f64::min);
            let end = all().map(|r| r.finished.unwrap_or(r.started)).fold(0.0, f64::max);
            let page = app.target.as_ref().map_or("", |t| origin(&t.url));
            let row = |r: &RequestEntry| {
                if !wide {
                    return request(app, r, page, width);
                }
                let bar = waterfall(r, start, end);
                let mut spans =
                    split(request(app, r, page, width - WATERFALL - 1), Span::raw(""), width - WATERFALL)
                        .spans;
                spans.push(bar);
                spans
            };
            entries.map(|(n, r)| numbered(n, row(r))).collect()
        }
        View::Sources => {
            let page = app.target.as_ref().map_or("", |t| origin(&t.url));
            let rows = app.sources.iter().skip(offset).take(height).enumerate();
            rows.map(|(n, r)| numbered(n, resource(app, r, page, width))).collect()
        }
        View::Application => {
            let rows = app.storage.iter().skip(offset).take(height).enumerate();
            rows.map(|(n, r)| numbered(n, storage(r, width))).collect()
        }
        View::Performance => {
            let rows = app.metrics.rows();
            rows.iter().skip(offset).take(height).enumerate().map(|(n, r)| numbered(n, metric(r))).collect()
        }
    };
    if !lines.is_empty() {
        return lines;
    }
    let hint = match (app.view, &app.target) {
        (_, None) => "연결된 탭이 없습니다. :tabs로 탭을 고르세요",
        (View::Elements, _) => "문서를 불러오는 중입니다",
        (View::Console, _) if app.console_filter > 0 => "이 필터에 맞는 로그가 없습니다. f로 필터를 바꾸세요",
        (View::Network, _) if app.network_filter > 0 => "이 필터에 맞는 요청이 없습니다. f로 필터를 바꾸세요",
        (View::Sources | View::Application | View::Performance, _) => "불러오는 중입니다",
        (View::Console, _) => "아직 로그가 없습니다. i를 눌러 JS를 입력하세요",
        (View::Network, _) => "아직 요청이 없습니다. r로 페이지를 새로고침하면 여기에 나타납니다",
    };
    vec![Line::from(format!("  {hint}")).dim()]
}

/// 목록 위의 필터 줄과 열 제목.
fn bars(app: &App, width: usize) -> Vec<Line<'static>> {
    let chips = |names: &[&str], active: usize| {
        let mut spans = vec![Span::raw(" ")];
        for (n, name) in names.iter().enumerate() {
            let style = if n == active { Style::new().reversed() } else { Style::new().dim() };
            spans.extend([Span::styled(format!(" {name} "), style), Span::raw(" ")]);
        }
        spans
    };
    if app.bars() == 0 {
        return vec![];
    }
    match app.view {
        View::Console => {
            let count = |filter| app.console.iter().filter(|e| e.matches(filter)).count();
            let summary = format!("오류 {}  경고 {}", count(1), count(2));
            vec![split(chips(&console::FILTERS, app.console_filter), summary.dim(), width)]
        }
        View::Network => {
            let visible = app.visible(View::Network);
            let shown = || visible.iter().filter_map(|n| app.network.entries().get(*n));
            let bytes = shown().filter_map(|r| r.size).sum();
            let failed = shown()
                .filter(|r| matches!(r.state, Status::Failed(_)) || r.http_status.is_some_and(|s| s >= 400))
                .count();
            let summary = format!("요청 {}  {}  실패 {failed}", visible.len(), human_size(bytes));
            let pad = |text: &str, width: usize| format!("{text}{}", " ".repeat(width - text.width()));
            let right = |text: &str| format!("{}{text}", " ".repeat(9 - text.width()));
            let (method, kind) = (pad("메서드", 8), pad("종류", 11));
            let title = format!("  상태 {method}{kind}{} {}  이름", right("크기"), right("시간"));
            let waterfall = if width >= WATERFALL_FROM { "워터폴" } else { "" };
            let waterfall = format!("{waterfall}{}", " ".repeat(WATERFALL - waterfall.width()));
            vec![
                split(chips(&network::FILTERS, app.network_filter), summary.dim(), width),
                split(vec![title.dim()], waterfall.dim(), width),
            ]
        }
        _ => vec![],
    }
}

/// 선택한 요소의 스타일 패널.
fn styles(app: &App, width: usize) -> Vec<Line<'static>> {
    let (all, cursor, width) = match app.popup {
        Some(Popup::Styles { cursor, .. }) => (&app.styles_all, Some(cursor), width.saturating_sub(2)),
        _ => (&app.styles, None, width),
    };
    if all.is_empty() {
        return vec![Line::from("스타일이 없습니다".dim())];
    }
    let row = |l: &StyleLine| {
        let source = fit(&l.source, width / 2);
        let text = fit(&l.text, width.saturating_sub(source.width() + 1));
        let mut spans = match l.kind {
            StyleKind::Title => vec![text.bold()],
            StyleKind::Selector => vec![text.magenta()],
            StyleKind::Overridden => vec![Span::styled(text, Style::new().dim().crossed_out())],
            StyleKind::Property => match text.split_once(':') {
                Some((name, value)) => vec![name.to_string().cyan(), Span::raw(format!(":{value}"))],
                None => vec![Span::raw(text)],
            },
        };
        if source.is_empty() {
            return Line::from(spans);
        }
        spans.push(Span::raw(" "));
        split(spans, source.dim(), width)
    };
    let rows = all.iter().enumerate().skip(app.styles_top()).take(app.page());
    rows.map(|(n, l)| match cursor {
        Some(cursor) => selectable(row(l).spans, n == cursor),
        None => row(l),
    })
    .collect()
}

/// 주소의 마지막 부분.
fn file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').find(|s| !s.is_empty()).map_or("(주소 없는 코드)".into(), readable_url)
}

/// 줄 번호, 중단점, 멈춘 자리와 함께 코드를 그린다.
fn code(app: &App, code: &Code, height: usize) -> Vec<Line<'static>> {
    let digits = code.digits();
    let focused = matches!(app.popup, Some(Popup::Code(_)));
    let here: Vec<&Breakpoint> = app.debugger.breakpoints.iter().filter(|b| b.url == code.url).collect();
    let paused = app.paused_in(code);
    let rows = code.rows.iter().enumerate().skip(code.top).take(height);
    rows.map(|(n, row)| {
        let breakpoint = here.iter().find(|b| code.holds(n, b.line, b.column));
        let mark = match breakpoint {
            _ if row.column > 0 && breakpoint.is_none() => Span::raw(" "),
            Some(b) if app.debugger.off => {
                if b.bound {
                    "○".dim()
                } else {
                    " ".into()
                }
            }
            Some(b) if !b.bound => "○".red(),
            Some(b) if !b.condition.is_empty() => "◆".yellow(),
            Some(_) => "●".red(),
            None => Span::raw(" "),
        };
        let number = if row.column == 0 { (row.line + 1).to_string() } else { String::new() };
        let stopped = paused.is_some_and(|(line, column)| code.holds(n, line, column));
        let text = clean(&code.text[row.range.clone()]);
        let text = if stopped { text.black().on_yellow() } else { Span::raw(text) };
        let spans = vec![format!("{number:>digits$}").dim(), mark, "│ ".dim(), text];
        selectable(spans, focused && n == code.cursor)
    })
    .collect()
}

/// 호출 스택, 변수, 중단점.
fn debug(app: &App, width: usize) -> Vec<Line<'static>> {
    let (cursor, top) = match app.popup {
        Some(Popup::Debug { cursor, top }) => (Some(cursor), top),
        _ => (None, 0),
    };
    let width = width.saturating_sub(2);
    let current = app.debugger.paused().map_or(0, |p| p.at);
    let row = |row: &DebugRow| match row {
        DebugRow::Title(text) => vec![fit(text, width).bold()],
        DebugRow::Frame(n) => {
            let frame = &app.debugger.paused().expect("a frame row needs a pause").frames[*n];
            let name = if *n == current { frame.name.clone().yellow() } else { frame.name.clone().into() };
            let place = app.debugger.place(frame);
            let name = Span::styled(fit(&name.content, width.saturating_sub(place.width() + 3)), name.style);
            split(vec![Span::raw("  "), name], place.dim(), width).spans
        }
        DebugRow::Variable(n) => {
            let variable = &app.debugger.variables[*n];
            let mark = match (&variable.property.object, variable.open) {
                (None, _) => "  ",
                (_, false) => "▸ ",
                (_, true) => "▾ ",
            };
            let indent = " ".repeat((variable.depth * 2).min(width / 2));
            let name = fit(&variable.property.name, width / 2);
            let room = width.saturating_sub(indent.len() + 4 + name.width());
            let value = fit(&variable.property.value, room);
            let colon = if value.is_empty() { "" } else { ": " };
            vec![Span::raw(indent), mark.into(), name.cyan(), colon.into(), Span::raw(value)]
        }
        DebugRow::Breakpoint(n) => {
            let b = &app.debugger.breakpoints[*n];
            let text = format!("  {}:{}", file_name(&b.url), b.line + 1);
            let condition = if b.bound { b.condition.clone() } else { "아직 없는 코드".into() };
            split(vec![Span::raw(fit(&text, width))], condition.dim(), width).spans
        }
    };
    let rows = app.debugger.rows();
    let rows = rows.iter().enumerate().skip(top).take(app.page());
    rows.map(|(n, r)| selectable(row(r), cursor == Some(n))).collect()
}

fn rules(app: &App, cursor: usize, top: usize, width: usize, height: usize) -> Vec<Line<'static>> {
    if app.intercept.rules.is_empty() {
        let hint = "  규칙이 없습니다. a로 추가하거나, Network에서 e 응답 고치기, b 멈추기, x 막기";
        return vec![Line::from(fit(hint, width)).dim()];
    }
    let row = |rule: &Rule| {
        let style = match rule.reply {
            _ if !rule.on => Style::new().dim(),
            Reply::Block => Style::new().red(),
            Reply::Stop => Style::new().yellow(),
            Reply::Answer(_) => Style::new().green(),
        };
        let note = match &rule.reply {
            Reply::Answer(answer) if answer.file => "고친 파일".into(),
            Reply::Answer(answer) => human_size(answer.body.len() as u64),
            _ => String::new(),
        };
        let pattern = fit(&readable_url(&rule.pattern), width.saturating_sub(14 + note.width()));
        let mark = if rule.on { "● " } else { "○ " };
        let spans = vec![Span::styled(format!("{mark}{:<7}", rule.name()), style), Span::raw(pattern)];
        split(spans, note.dim(), width.saturating_sub(2)).spans
    };
    let rows = app.intercept.rules.iter().enumerate().skip(top).take(height);
    rows.map(|(n, r)| selectable(row(r), n == cursor)).collect()
}

fn resource(app: &App, r: &Resource, page: &str, width: usize) -> Vec<Span<'static>> {
    let (kind, color) = match r.kind.as_str() {
        "Script" => ("JS".to_string(), Color::Yellow),
        "Stylesheet" => ("CSS".into(), Color::Blue),
        "Source" => {
            let name = r.url.split(['?', '#']).next().unwrap_or_default().rsplit('/').next();
            let extension = name.and_then(|n| n.rsplit_once('.')).map_or("원본", |(_, e)| e);
            (fit(&extension.to_uppercase(), 4), Color::Green)
        }
        _ => ("HTML".into(), Color::Magenta),
    };
    let size = if r.size > 0 { human_size(r.size) } else { "-".into() };
    let mut note = Vec::new();
    if app.intercept.edited(&r.url).is_some() {
        note.push("고침".to_string());
    }
    match app.debugger.breakpoints.iter().filter(|b| b.url == r.url).count() {
        0 => {}
        count => note.push(format!("● {count}")),
    }
    let note = note.join("  ");
    let room = width.saturating_sub(17 + note.width());
    let spans = vec![
        Span::styled(format!("{kind}{}", " ".repeat(5usize.saturating_sub(kind.width()))), color),
        format!("{size:>9}  ").dim(),
        Span::raw(short_url(&r.url, page, room)),
    ];
    if note.is_empty() { spans } else { split(spans, note.yellow(), width).spans }
}

fn storage(row: &StorageRow, width: usize) -> Vec<Span<'static>> {
    match row {
        StorageRow::Header(area, count) => vec![format!("{} ({count})", area.name()).bold().cyan()],
        StorageRow::Item(item) => {
            let key_width = (width / 3).min(32);
            let key = fit(&item.key, key_width);
            let gap = " ".repeat(key_width - key.width() + 2);
            let flags = fit(&item.flags, width / 3);
            let room = width.saturating_sub(key_width + 5 + flags.width());
            let spans =
                vec![Span::raw("  "), key.yellow(), Span::raw(gap), Span::raw(fit(&item.value, room))];
            split(spans, flags.dim(), width).spans
        }
    }
}

fn metric(row: &MetricRow) -> Vec<Span<'static>> {
    let gap = " ".repeat(28usize.saturating_sub(row.name.width()));
    let style = match row.rating {
        Rating::None => Style::new(),
        Rating::Good => Style::new().green(),
        Rating::Fair => Style::new().yellow(),
        Rating::Poor => Style::new().red(),
    };
    let highest = row.history.iter().copied().fold(0.0, f64::max);
    let bar = |v: &f64| {
        ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'][if highest > 0.0 { (v / highest * 7.0) as usize } else { 0 }]
    };
    let graph: String = row.history.iter().map(bar).collect();
    vec![Span::raw(row.name), Span::raw(gap), Span::styled(format!("{:<12}", row.value), style), graph.cyan()]
}

/// `page`와 출처가 같으면 경로만 보여 준다.
fn short_url(url: &str, page: &str, width: usize) -> String {
    let path = url.strip_prefix(page).filter(|p| !page.is_empty() && p.starts_with('/'));
    fit(&readable_url(path.unwrap_or(url)), width)
}

const WATERFALL: usize = 24;
const WATERFALL_FROM: usize = 110;

/// 전체 시간에서 요청이 차지한 구간.
fn waterfall(r: &RequestEntry, start: f64, end: f64) -> Span<'static> {
    let scale = (WATERFALL as f64) / (end - start).max(0.001);
    let from = (((r.started - start) * scale) as usize).min(WATERFALL - 1);
    let to = (((r.finished.unwrap_or(end) - start) * scale).ceil() as usize).clamp(from + 1, WATERFALL);
    let bar = format!("{}{}{}", " ".repeat(from), "━".repeat(to - from), " ".repeat(WATERFALL - to));
    if r.finished.is_some() { bar.cyan() } else { bar.dim() }
}

fn selectable(spans: Vec<Span<'static>>, selected: bool) -> Line<'static> {
    let mut line = Line::from(vec![Span::raw(if selected { "> " } else { "  " })]);
    line.spans.extend(spans);
    if selected { line.style(Modifier::REVERSED) } else { line }
}

fn element(row: &Row, shift: usize, width: usize) -> Vec<Span<'static>> {
    let mark = match row.fold {
        Fold::Leaf => "  ",
        Fold::Closed => "▸ ",
        Fold::Open => "▾ ",
    };
    let indent = " ".repeat((row.depth * 2).saturating_sub(shift).min(width));
    let label = fit(&row.label, width.saturating_sub(indent.len() + 2));
    let mut spans = vec![Span::raw(indent), Span::raw(mark)];
    match label.as_bytes() {
        [b'<', b'!', ..] => spans.push(label.dim()),
        [b'<', ..] => {
            let name = label.find([' ', '>']).unwrap_or(label.len());
            let tag = open_tag_end(&label);
            spans.push(label[..name].to_string().cyan());
            spans.push(label[name..tag].to_string().yellow());
            spans.push(Span::raw(label[tag..].to_string()));
        }
        [b'#', ..] => spans.push(label.magenta()),
        _ => spans.push(Span::raw(label)),
    }
    spans
}

/// 여는 태그가 끝나는 위치. 따옴표 안의 `>`는 건너뛴다.
fn open_tag_end(label: &str) -> usize {
    let mut quoted = false;
    let end = label.bytes().position(|b| {
        quoted ^= b == b'"';
        b == b'>' && !quoted
    });
    end.map_or(label.len(), |n| n + 1)
}

fn log_entry(entry: &ConsoleEntry, source: &str, width: usize) -> Vec<Span<'static>> {
    let (mark, style) = match entry.level {
        Level::Log => ("  ", Style::new()),
        Level::Info => ("I ", Style::new().blue()),
        Level::Warn => ("W ", Style::new().yellow()),
        Level::Error => ("E ", Style::new().red()),
        Level::Debug => ("D ", Style::new().dim()),
        Level::Input => ("› ", Style::new().cyan()),
        Level::Output => ("‹ ", Style::new()),
    };
    let source = fit(source, width / 3);
    let room = width.saturating_sub(2 + source.width() + 1);
    let text = fit(&entry.text, room);
    let gap = " ".repeat(room.saturating_sub(text.width()) + 1);
    vec![Span::styled(mark, style), Span::styled(text, style), Span::raw(gap), source.dim()]
}

/// `page`와 출처가 같은 요청은 경로만 보여 준다.
fn request(app: &App, r: &RequestEntry, page: &str, width: usize) -> Vec<Span<'static>> {
    let (status, color) = match (&r.state, r.http_status) {
        _ if app.intercept.is_held(&r.id) => ("STOP".into(), Color::Yellow),
        (Status::Failed(_), _) => ("ERR".into(), Color::Red),
        (Status::Done, None) => ("-".into(), Color::DarkGray),
        (_, None) => ("...".into(), Color::DarkGray),
        (_, Some(code)) => (
            code.to_string(),
            match code {
                400.. => Color::Red,
                300..400 => Color::Yellow,
                _ => Color::Green,
            },
        ),
    };
    let size = match r {
        _ if r.answered => "규칙".into(),
        _ if r.cached => "캐시".into(),
        _ => r.size.map_or("-".into(), human_size),
    };
    let size = format!("{}{size}", " ".repeat(9usize.saturating_sub(size.width())));
    let time = r.millis().map_or("-".into(), |ms| format!("{ms} ms"));
    let facts = format!(" {:<7} {:<10} {size} {time:>9}  ", fit(&r.method, 7), fit(&r.kind, 10));
    let url = short_url(&r.url, page, width.saturating_sub(facts.width() + 4));
    vec![Span::styled(format!("{status:<4}"), color), Span::raw(facts).dim(), Span::raw(url)]
}

/// 왼쪽 내용과 오른쪽 끝에 붙는 내용을 한 줄에 놓는다. 좁으면 오른쪽을 줄인다.
fn split(mut left: Vec<Span<'static>>, right: Span<'static>, width: usize) -> Line<'static> {
    let used: usize = left.iter().map(|s| s.content.width()).sum();
    let text = fit(&right.content, width.saturating_sub(used + 1));
    left.push(Span::raw(" ".repeat(width.saturating_sub(used + text.width()))));
    left.push(Span::styled(text, right.style));
    Line::from(left)
}

/// `clean`한 뒤 화면 폭에 맞춘다. 넘치면 끝에 `…`를 붙인다.
fn fit(s: &str, width: usize) -> String {
    // 아주 긴 로그를 매번 전부 훑지 않는다.
    let head = s.char_indices().nth(width * 2 + 1).map_or(s, |(n, _)| &s[..n]);
    let text = clean(head);
    if head.len() == s.len() && text.width() <= width {
        return text;
    }
    let mut out = String::new();
    let mut used = 1;
    for c in text.chars() {
        used += c.width().unwrap_or(0);
        if used > width {
            break;
        }
        out.push(c);
    }
    if width > 0 { out + "…" } else { out }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    use ratatui::layout::Position;
    use serde_json::{Value, json};
    use unicode_width::UnicodeWidthStr;

    use super::*;
    use crate::app::panels::{Area, StorageItem};
    use crate::app::{Msg, Outcome};
    use crate::cdp::browser::Target;
    use crate::cdp::client::CdpEvent;

    fn target() -> Target {
        Target { id: "t".into(), title: "제목".into(), url: "http://localhost:3000/".into() }
    }

    fn el(id: i64, name: &str, children: Vec<Value>) -> Value {
        json!({ "nodeId": id, "nodeType": 1, "localName": name, "childNodeCount": children.len(),
            "children": children, "attributes": ["class", "a"] })
    }

    fn open(body: Vec<Value>) -> App {
        let mut app = App::new();
        app.update(Msg::Resize(80, 24));
        app.attach(target());
        done(&mut app, Outcome::Attached(target()));
        let html = el(1, "html", vec![el(2, "body", body)]);
        let root = json!({ "nodeId": 9, "nodeType": 9, "childNodeCount": 1, "children": [html] });
        done(&mut app, Outcome::Document(Ok(json!({ "root": root }))));
        app
    }

    fn done(app: &mut App, outcome: Outcome) {
        app.update(Msg::Done { conn: app.conn, outcome });
    }

    fn event(app: &mut App, method: &str, params: Value) {
        app.update(Msg::Cdp { conn: app.conn, event: CdpEvent { method: method.into(), params } });
    }

    fn log(app: &mut App, kind: &str, message: &str) {
        let args = json!([{ "type": "string", "value": message }]);
        let frames = json!({ "callFrames": [{ "url": "http://a/app.js", "lineNumber": 0 }] });
        event(app, "Runtime.consoleAPICalled", json!({ "type": kind, "args": args, "stackTrace": frames }));
    }

    fn keys(app: &mut App, input: &str) {
        for c in input.chars() {
            let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
            app.update(Msg::Key { key: KeyEvent::from(code), burst: false });
        }
    }

    fn render(app: &App, width: u16, height: u16) -> (Vec<String>, Option<Position>) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| draw(f, app)).unwrap();
        let cursor = terminal.backend().cursor_position();
        let buffer = terminal.backend().buffer();
        let lines = (0..height).map(|y| {
            let mut line = String::new();
            let mut x = 0;
            while x < width {
                let symbol = buffer[(x, y)].symbol();
                line.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            line.trim_end().to_string()
        });
        (lines.collect(), terminal.backend().cursor_visible().then_some(cursor))
    }

    fn screen(app: &App) -> Vec<String> {
        render(app, 80, 24).0
    }

    #[test]
    fn draws_elements() {
        let mut app = open(vec![el(3, "ul", vec![el(4, "li", vec![])]), el(5, "p", vec![])]);
        keys(&mut app, "jj");
        let lines = screen(&app);
        assert!(lines[0].starts_with(" 1 Elements  2 Con  3 Net  4 Sou "), "{}", lines[0]);
        assert!(lines[0].ends_with("http://localhost:3000/"), "{}", lines[0]);
        assert_eq!(lines[1], "  ▾ <html class=\"a\">");
        assert_eq!(lines[3], ">     ▸ <ul class=\"a\">");
        assert_eq!(lines[4], "        <p class=\"a\">");
        assert!(
            lines[23].starts_with(" NORMAL  s 스타일") && lines[23].ends_with("? 도움말"),
            "{}",
            lines[23]
        );

        done(&mut app, Outcome::Hits { query: "buy".into(), result: Ok(vec![4, 5]) });
        assert!(screen(&app)[23].ends_with("/buy  1/2"), "{}", screen(&app)[23]);
    }

    #[test]
    fn draws_the_styles_pane_when_wide() {
        let mut app = open(vec![]);
        app.update(Msg::Resize(120, 24));
        let node = app.dom.selected;
        let rule = json!({ "cssProperties": [{ "name": "color", "value": "red\u{1b}", "range": {} }] });
        let matched = json!({ "inlineStyle": rule });
        done(&mut app, Outcome::Styles { node, matched, box_model: Value::Null });
        let lines = render(&app, 120, 24).0;
        assert!(lines[1].contains("<html") && lines[1].ends_with("│ element.style {"), "{}", lines[1]);
        assert!(lines[2].ends_with("│   color: red�;"), "{}", lines[2]);
        assert!(!screen(&open(vec![]))[1].contains('│'));
    }

    #[test]
    fn draws_the_style_list_with_a_cursor() {
        let rule = json!({ "styleSheetId": "i", "cssText": "color: redd;",
            "range": { "startLine": 0, "startColumn": 0, "endLine": 0, "endColumn": 12 },
            "cssProperties": [{ "name": "color", "value": "redd", "parsedOk": false,
                "range": { "startLine": 0, "startColumn": 0, "endLine": 0, "endColumn": 12 } }] });
        for width in [80, 120] {
            let mut app = open(vec![]);
            app.update(Msg::Resize(width, 24));
            keys(&mut app, "s");
            let matched = json!({ "inlineStyle": rule });
            let node = app.dom.selected;
            done(&mut app, Outcome::Styles { node, matched, box_model: Value::Null });
            keys(&mut app, "j");
            let lines = render(&app, width, 24).0;
            assert!(lines[2].contains(">   color: redd;") && lines[2].ends_with("잘못된 값"), "{}", lines[2]);
            assert_eq!(lines[1].contains("<html"), width == 120, "{}", lines[1]);
            assert!(lines[23].contains("a 추가") && !lines[23].contains('…'), "{}", lines[23]);
            keys(&mut app, "\n");
            assert!(render(&app, width, 24).0[23].starts_with(" STYLE  color: redd"));
        }
    }

    #[test]
    fn draws_the_editor() {
        let mut app = open(vec![]);
        keys(&mut app, "e");
        let html = format!("<p>\t한글\u{1b}</p>\n{}\n끝", "x".repeat(100));
        done(&mut app, Outcome::Html { node: 1, result: Ok(html) });
        let (lines, cursor) = render(&app, 80, 24);
        assert_eq!((lines[1].as_str(), lines[2].len(), lines[3].len()), ("<p>  한글�</p>", 79, 21));
        assert!(lines[4] == "끝" && lines[23].starts_with(" NORMAL  i 입력"), "{lines:?}");
        assert_eq!(cursor, Some(Position::new(0, 1)));
        keys(&mut app, ":q");
        let (lines, cursor) = render(&app, 80, 24);
        assert_eq!((lines[23].as_str(), cursor), (":q", Some(Position::new(2, 23))));
        app.update(Msg::Key { key: KeyEvent::from(KeyCode::Esc), burst: false });
        keys(&mut app, "d");
        assert!(screen(&app)[23].ends_with(" d"));
        app.update(Msg::Key { key: KeyEvent::from(KeyCode::Esc), burst: false });
        keys(&mut app, "i");
        assert!(screen(&app)[23].starts_with(" INSERT  Esc"));
        for _ in 0..40 {
            keys(&mut app, "\n");
        }
        assert_eq!(render(&app, 80, 24).1, Some(Position::new(0, 22)));
    }

    #[test]
    fn draws_completions_next_to_the_text() {
        let mut app = open(vec![]);
        keys(&mut app, "2ix = do");
        let names = ["document", "dog", "do1", "do2", "do3", "do4", "do5", "do6"].map(|n| (n.to_string(), 0));
        done(&mut app, Outcome::Completions { serial: 1, base: None, names: Some(names.to_vec()) });
        let lines = screen(&app);
        let column = lines[23].chars().position(|c| c == 'd').unwrap();
        for (row, name) in [(17, "document"), (18, "do1"), (22, "do5")] {
            let shown: String = lines[row].chars().skip(column).collect();
            assert!(shown.starts_with(name), "{row} {lines:?}");
        }
        assert!(!lines.iter().any(|l| l.contains("do6") || l.contains("dog")), "only six at a time");
        for (width, height) in [(1, 1), (12, 3), (20, 4), (80, 2)] {
            app.update(Msg::Resize(width, height));
            render(&app, width, height);
        }
    }

    #[test]
    fn draws_the_new_panels() {
        let mut app = open(vec![]);
        app.update(Msg::Resize(140, 24));
        keys(&mut app, "4");
        let resource = |url: &str, kind: &str| Resource {
            frame: "t".into(),
            url: url.into(),
            kind: kind.into(),
            size: 0,
        };
        done(&mut app, Outcome::Sources(Ok(vec![resource("http://localhost:3000/a.js", "Script")])));
        assert_eq!(render(&app, 140, 24).0[1], ">  JS           -  /a.js".replacen("  ", " ", 1));
        keys(&mut app, "5");
        let item = StorageItem {
            area: Area::Local,
            key: "토큰".into(),
            value: "값\u{7}".into(),
            scope: None,
            flags: String::new(),
        };
        done(&mut app, Outcome::Storage(vec![StorageRow::Header(Area::Local, 1), StorageRow::Item(item)]));
        let lines = render(&app, 140, 24).0;
        assert!(
            lines[1].contains("Local Storage (1)") && lines[2].contains("토큰") && lines[2].ends_with("값�"),
            "{lines:?}"
        );
        keys(&mut app, "6");
        for n in [1.0, 2.0] {
            let metrics = json!({ "metrics": [{ "name": "Timestamp", "value": n }, { "name": "TaskDuration", "value": n / 2.0 }] });
            done(&mut app, Outcome::Metrics { metrics, vitals: json!({ "lcp": 900 }) });
        }
        let lines = render(&app, 140, 24).0;
        assert!(lines[1].contains("LCP") && lines[1].ends_with("900 ms"), "{}", lines[1]);
        assert!(
            lines.iter().any(|l| l.contains("CPU") && l.contains("50%") && l.ends_with('█')),
            "{lines:?}"
        );
    }

    #[test]
    fn draws_code_and_the_debugger() {
        use crate::app::debug::Breakpoint;
        for width in [80, 120] {
            let mut app = open(vec![]);
            app.update(Msg::Resize(width, 24));
            let parsed = json!({ "scriptId": "7", "url": "http://a/x.js", "startLine": 0, "startColumn": 0 });
            event(&mut app, "Debugger.scriptParsed", parsed);
            keys(&mut app, "4");
            let url = "http://a/x.js".to_string();
            let file = Resource { frame: "t".into(), url: url.clone(), kind: "Script".into(), size: 0 };
            done(&mut app, Outcome::Sources(Ok(vec![file])));
            let effects = app.update(Msg::Key { key: KeyEvent::from(KeyCode::Enter), burst: false });
            let [crate::app::Effect::LoadCode(item)] = &effects[..] else { panic!("{effects:?}") };
            let text = format!("let a;\n\tfoo();\u{1b}\n{}", "긴".repeat(100));
            done(&mut app, Outcome::Code { item: item.clone(), result: Ok(text) });
            let wanted = Breakpoint { id: "b".into(), url, line: 1, bound: true, ..Breakpoint::default() };
            done(&mut app, Outcome::Breakpoint(Ok(wanted)));
            let lines = render(&app, width, 24).0;
            assert!(lines[1].starts_with(">   1 │ let a;"), "{}", lines[1]);
            assert!(lines[2].starts_with("    2●│   foo();\u{fffd}"), "{}", lines[2]);
            assert!(lines[4].starts_with("      │ 긴"), "{}", lines[4]);
            assert_eq!(lines[2].contains("x.js:2"), width == 120, "{}", lines[2]);

            let scope = json!({ "type": "local", "object": { "type": "object", "objectId": "o" } });
            let frame = json!({ "callFrameId": "c", "functionName": "가나다", "scopeChain": [scope],
                "location": { "scriptId": "7", "lineNumber": 1, "columnNumber": 1 } });
            event(&mut app, "Debugger.paused", json!({ "callFrames": [frame], "reason": "other" }));
            assert!(render(&app, width, 24).0[0].contains("멈춤 x.js:2"));
            keys(&mut app, "s");
            let lines = render(&app, width, 24).0;
            let row = lines.iter().find(|l| l.contains("가나다")).unwrap();
            assert!(row.contains(">   가나다") && row.ends_with("x.js:2"), "{row}");
            assert!(lines.iter().any(|l| l.contains("▾ Local")), "{lines:?}");
            assert_eq!(lines[1].contains("let a;"), width == 120);
        }
    }

    #[test]
    fn draws_rules_and_held_requests() {
        let mut app = open(vec![]);
        keys(&mut app, "3s");
        assert!(screen(&app)[1].contains("규칙이 없습니다"));
        keys(&mut app, "a/api\na/x\n");
        let lines = screen(&app);
        assert!(lines[1].starts_with("  ● stop   */api*") && lines[2].starts_with("> ●"), "{lines:?}");
        assert!(lines[0].contains("규칙 2"), "{}", lines[0]);
        app.update(Msg::Key { key: KeyEvent::from(KeyCode::Esc), burst: false });
        let request = json!({ "url": "http://a/api", "method": "GET", "headers": {} });
        let params = json!({ "requestId": "1", "timestamp": 1.0, "type": "Fetch", "request": request });
        event(&mut app, "Network.requestWillBeSent", params);
        event(
            &mut app,
            "Fetch.requestPaused",
            json!({ "requestId": "i", "networkId": "1", "request": request }),
        );
        assert!(screen(&app)[3].starts_with("> STOP GET"), "{}", screen(&app)[3]);
    }

    #[test]
    fn deep_nodes_stay_on_screen() {
        let deep = (10..110).rev().fold(el(200, "b", vec![]), |child, id| el(id, "div", vec![child]));
        let mut app = open(vec![deep]);
        done(&mut app, Outcome::Hits { query: "b".into(), result: Ok(vec![200]) });
        let lines = screen(&app);
        let row = lines.iter().find(|l| l.starts_with('>')).unwrap();
        assert!(row.contains("<b class=\"a\">"), "{row}");
    }

    #[test]
    fn draws_console() {
        let mut app = open(vec![]);
        log(&mut app, "error", "망함\n둘째 줄");
        log(&mut app, "warning", &"긴 글 ".repeat(100));
        keys(&mut app, "2");
        let lines = screen(&app);
        assert!(lines[1].ends_with("오류 1  경고 1"), "{}", lines[1]);
        assert!(lines[2].starts_with("  E 망함⏎둘째 줄") && lines[2].ends_with("app.js:1"), "{}", lines[2]);
        assert!(lines[3].starts_with("> W 긴 글") && lines[3].ends_with("… app.js:1"), "{}", lines[3]);
    }

    #[test]
    fn draws_network() {
        let mut app = open(vec![]);
        let request = json!({ "url": "http://a/api", "method": "POST", "headers": {} });
        for id in ["1", "2", "3"] {
            let params = json!({ "requestId": id, "timestamp": 1.0, "type": "Fetch", "request": request });
            event(&mut app, "Network.requestWillBeSent", params);
        }
        let response = json!({ "status": 404, "mimeType": "", "headers": {} });
        event(&mut app, "Network.responseReceived", json!({ "requestId": "1", "response": response }));
        let finished = json!({ "requestId": "1", "timestamp": 1.25, "encodedDataLength": 1234 });
        event(&mut app, "Network.loadingFinished", finished);
        let failed = json!({ "requestId": "2", "timestamp": 1.5, "errorText": "net::ERR_FAILED" });
        event(&mut app, "Network.loadingFailed", failed);
        keys(&mut app, "3");
        let lines = screen(&app);
        assert!(
            lines[1].contains("Fetch/XHR") && lines[1].ends_with("요청 3  1.2 kB  실패 2"),
            "{}",
            lines[1]
        );
        assert_eq!(lines[2].find("이름").map(|n| lines[2][..n].width()), lines[3].find("http"));
        let words = |n: usize| lines[n + 2].split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(words(1), "404 POST Fetch 1.2 kB 250 ms http://a/api");
        assert_eq!(words(2), "ERR POST Fetch - 500 ms http://a/api");
        assert_eq!(words(3), "> ... POST Fetch - - http://a/api");
        assert_eq!(lines[3].find("http"), lines[5].find("http"));
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let mut app = open(vec![json!({ "nodeId": 3, "nodeType": 3, "nodeValue": "\x1b[31m글" })]);
        event(&mut app, "Page.frameNavigated", json!({ "frame": { "url": "http://a/\x1b[2J" } }));
        log(&mut app, "log", "\x1b[2J한글\x07\u{9b}31m");
        let mut all = screen(&app).join("\n");
        keys(&mut app, "2");
        all += &screen(&app).join("\n");
        keys(&mut app, "\n");
        all += &screen(&app).join("\n");
        let mut tab = target();
        tab.title = "\x1b]0;x\x07".into();
        done(&mut app, Outcome::Tabs(Ok(vec![tab])));
        all += &screen(&app).join("\n");
        app.status = "\x1b[0m".into();
        all += &screen(&app).join("\n");
        assert!(all.contains("한글"));
        assert!(all.chars().all(|c| c == '\n' || !c.is_control()), "{all:?}");
    }

    #[test]
    fn prompt_cursor_uses_display_width() {
        let mut app = open(vec![]);
        keys(&mut app, "2i가a");
        let (lines, cursor) = render(&app, 80, 24);
        assert!(lines[23].starts_with(" INSERT  › 가a"), "{}", lines[23]);
        let start = " INSERT  › ".width() as u16;
        assert_eq!(cursor, Some(Position::new(start + 3, 23)));

        keys(&mut app, &"나".repeat(100));
        let (lines, cursor) = render(&app, 40, 24);
        assert!(lines[23].ends_with('나'));
        assert!(cursor.unwrap().x < 40);
        app.update(Msg::Paste("x\ny".into()));
        assert!(screen(&app)[22].contains("Enter"), "the hint shows above the prompt");
    }

    #[test]
    fn urls_are_readable() {
        let mut app = open(vec![]);
        event(
            &mut app,
            "Page.frameNavigated",
            json!({ "frame": { "url": "http://localhost:3000/%ED%95%9C" } }),
        );
        for url in ["http://localhost:3000/%EA%B8%80", "http://localhost:30001/x", "http://localhost:3000"] {
            let request = json!({ "url": url, "method": "GET", "headers": {} });
            let params = json!({ "requestId": url, "timestamp": 1.0, "type": "Fetch", "request": request });
            event(&mut app, "Network.requestWillBeSent", params);
        }
        keys(&mut app, "3");
        let lines = screen(&app);
        assert!(lines[0].ends_with("http://localhost:3000/한"), "{}", lines[0]);
        assert!(lines[3].ends_with(" /글"), "{}", lines[3]);
        assert!(lines[4].ends_with(" http://localhost:30001/x"), "{}", lines[4]);
        assert!(lines[5].ends_with(" http://localhost:3000"), "{}", lines[5]);
    }

    #[test]
    fn detects_unstable_widths() {
        let check = |text: &str| has_unstable_width(&Buffer::with_lines([text]));
        assert!(!check("› <h1>한글 漢字 é … ▸</h1>"));
        for text in ["مرحبا", "👨‍👩‍👧", "🇰🇷", "e\u{301}", "ไทย"] {
            assert!(check(text), "{text}");
        }
    }

    #[test]
    fn hides_the_cursor_in_normal_mode() {
        assert_eq!(render(&open(vec![]), 80, 24).1, None);
    }

    #[test]
    fn scrolls_to_the_cursor() {
        let mut app = open((10..1010).map(|id| el(id, &format!("i{id}"), vec![])).collect());
        done(&mut app, Outcome::Hits { query: "x".into(), result: Ok(vec![510]) });
        let lines = screen(&app);
        assert_eq!(lines.iter().filter(|l| l.starts_with('>') && l.contains("<i510")).count(), 1);
    }

    #[test]
    fn draws_popups() {
        let mut app = open(vec![]);
        done(&mut app, Outcome::Tabs(Ok(vec![target(), target()])));
        keys(&mut app, "j");
        let lines = screen(&app);
        assert!(
            lines[0].contains("2/2") && lines[0].contains("Enter") && lines[1].starts_with("  제목"),
            "{lines:?}"
        );
        assert!(lines[2].starts_with("> 제목") && lines[2].contains("http://localhost:3000/"));
        keys(&mut app, "q:!x\n");
        done(&mut app, Outcome::Piped(Ok("a\nb".into())));
        let lines = screen(&app);
        assert_eq!((lines[1].trim(), lines[2].trim()), ("a", "b"));
        assert!(lines[0].contains("Esc"));
    }

    #[test]
    fn explains_empty_and_disconnected_states() {
        let mut app = App::new();
        assert!(screen(&app)[1].contains(":tabs"));
        app.attach(target());
        done(&mut app, Outcome::Attached(target()));
        for key in ["2", "3"] {
            keys(&mut app, key);
            assert!(!screen(&app)[1].is_empty());
        }
        app.update(Msg::Closed { conn: app.conn, reason: "닫힘".into() });
        assert!(screen(&app)[0].ends_with("연결 안 됨"));
    }

    #[test]
    fn shows_running_and_pending_keys() {
        let mut app = open(vec![]);
        keys(&mut app, "y");
        assert!(screen(&app)[23].ends_with('y'));
        keys(&mut app, "y2i1\n");
        app.update(Msg::Key { key: KeyEvent::from(KeyCode::Esc), burst: false });
        assert!(screen(&app)[23].contains("Ctrl-c"));
    }

    #[test]
    fn survives_tiny_terminals() {
        let mut app = open(vec![el(3, "p", vec![])]);
        log(&mut app, "log", "한글");
        let paused = json!({ "callFrames": [{ "functionName": "f", "scopeChain": [],
            "location": { "scriptId": "7", "lineNumber": 0, "columnNumber": 0 } }], "reason": "other" });
        event(&mut app, "Debugger.paused", paused);
        keys(&mut app, "1");
        for input in ["1", "2", "3", "4", "4s", "3s", "5", "6", "2\n", "q2i한글", "\n"] {
            keys(&mut app, input);
            for (width, height) in
                [(0, 0), (1, 1), (2, 2), (10, 3), (3, 24), (80, 1), (100, 2), (100, 9), (110, 12)]
            {
                app.update(Msg::Resize(width, height));
                render(&app, width, height);
            }
        }
    }
}
