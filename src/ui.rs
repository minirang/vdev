//! `App`을 그린다. 상태는 바꾸지 않는다.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::console::{self, ConsoleEntry, Level};
use crate::app::dom::{Fold, Row};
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
        let rows = styles(app, usize::from(pane) - 2);
        for y in 1..last {
            let mut row = rows.get(usize::from(y) - 1).cloned().unwrap_or_default();
            row.spans.insert(0, "│ ".dim());
            f.render_widget(row, Rect { x: width, width: pane, ..line(y) });
        }
    }
    if let Some(editor) = app.editor() {
        let (row, column) = editor.cursor;
        f.render_widget(editor_status(app, area.width.into()), line(last));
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
        (None, Some(target)) => (readable_url(&target.url), Style::new().cyan()),
        (None, None) => ("연결 안 됨".into(), Style::new().red()),
    };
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
        (Some(Popup::Request { .. } | Popup::Output { .. }), _) => "j/k 이동  / 검색  yy 복사  Esc 닫기",
        (Some(Popup::Tabs { .. }), _) => "",
        (None, _) if app.target.is_none() => ":tabs 탭 고르기  ? 도움말",
        (None, View::Elements) => "s 스타일  e HTML 고치기  v 전체 보기  dd 삭제  u 되돌리기  ? 도움말",
        (None, View::Console) => "i JS 입력  Enter 전체 보기  f 필터  yy 복사  ? 도움말",
        (None, View::Network) => "Enter 상세  f 필터  yc curl 복사  r 새로고침  ? 도움말",
        (None, View::Sources) => "Enter 내용 보기  / 검색  yy 복사  ? 도움말",
        (None, View::Application) => "Enter 값 보기  e 고치기  a 추가  dd 삭제  ? 도움말",
        (None, View::Performance) => "r 새로고침  ? 도움말",
    }
}

fn editor_status(app: &App, width: usize) -> Line<'static> {
    let mut spans = vec![Span::styled(" EDIT ", Style::new().reversed().bold()), Span::raw(" ")];
    spans.push(match app.status.is_empty() {
        true => "Ctrl-s 적용  Esc 취소".dim(),
        false => Span::styled(fit(&app.status, width.saturating_sub(7)), status_style(app)),
    });
    Line::from(spans)
}

fn status_style(app: &App) -> Style {
    if app.status_is_error { Style::new().red() } else { Style::new().green() }
}

/// 입력 줄과 커서의 열. 커서가 보이도록 앞부분을 잘라 낸다.
fn prompt(app: &App, width: usize) -> (Line<'static>, u16) {
    let (name, sign) = match app.mode {
        Mode::Insert => (" INSERT ", " › "),
        Mode::Search => (" SEARCH ", " /"),
        Mode::Edit => (app.edit_name(), " "),
        _ => (" COMMAND ", " :"),
    };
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
        Some(Popup::Styles { .. }) | None => {}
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
            entries.map(|(n, e)| numbered(n, log_entry(e, width))).collect()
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
                    return request(r, page, width);
                }
                let bar = waterfall(r, start, end);
                let mut spans =
                    split(request(r, page, width - WATERFALL - 1), Span::raw(""), width - WATERFALL).spans;
                spans.push(bar);
                spans
            };
            entries.map(|(n, r)| numbered(n, row(r))).collect()
        }
        View::Sources => {
            let page = app.target.as_ref().map_or("", |t| origin(&t.url));
            let rows = app.sources.iter().skip(offset).take(height).enumerate();
            rows.map(|(n, r)| numbered(n, resource(r, page, width))).collect()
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

fn resource(r: &Resource, page: &str, width: usize) -> Vec<Span<'static>> {
    let (kind, color) = match r.kind.as_str() {
        "Script" => ("JS", Color::Yellow),
        "Stylesheet" => ("CSS", Color::Blue),
        _ => ("HTML", Color::Magenta),
    };
    let size = if r.size > 0 { human_size(r.size) } else { "-".into() };
    vec![
        Span::styled(format!("{kind:<5}"), color),
        format!("{size:>9}  ").dim(),
        Span::raw(short_url(&r.url, page, width.saturating_sub(16))),
    ]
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

fn log_entry(entry: &ConsoleEntry, width: usize) -> Vec<Span<'static>> {
    let (mark, style) = match entry.level {
        Level::Log => ("  ", Style::new()),
        Level::Info => ("I ", Style::new().blue()),
        Level::Warn => ("W ", Style::new().yellow()),
        Level::Error => ("E ", Style::new().red()),
        Level::Debug => ("D ", Style::new().dim()),
        Level::Input => ("› ", Style::new().cyan()),
        Level::Output => ("‹ ", Style::new()),
    };
    let source = fit(&entry.source, width / 3);
    let room = width.saturating_sub(2 + source.width() + 1);
    let text = fit(&entry.text, room);
    let gap = " ".repeat(room.saturating_sub(text.width()) + 1);
    vec![Span::styled(mark, style), Span::styled(text, style), Span::raw(gap), source.dim()]
}

/// `page`와 출처가 같은 요청은 경로만 보여 준다.
fn request(r: &RequestEntry, page: &str, width: usize) -> Vec<Span<'static>> {
    let (status, color) = match (&r.state, r.http_status) {
        (Status::Failed(_), _) => ("ERR".into(), Color::Red),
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
    let size = if r.cached { "캐시".into() } else { r.size.map_or("-".into(), human_size) };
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
        assert!(lines[4] == "끝" && lines[23].starts_with(" EDIT  Ctrl-s"), "{lines:?}");
        assert_eq!(cursor, Some(Position::new(0, 1)));
        for _ in 0..40 {
            keys(&mut app, "\n");
        }
        assert_eq!(render(&app, 80, 24).1, Some(Position::new(0, 22)));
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
        for input in ["1", "2", "3", "4", "5", "6", "2\n", "q2i한글", "\n"] {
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
