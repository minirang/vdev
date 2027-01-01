//! 열어 둔 화면을 페이지와 브라우저에 맞춰 새로 고친다.

use super::*;

/// 다시 불러온 문서에서 선택했던 요소를 찾아보는 횟수. 스크립트가 늦게 그리는 페이지도 있다.
const TRIES: u8 = 8;

/// 상세 화면에 띄운 것.
pub(super) enum Viewing {
    Node(NodeId),
    Source(Resource),
    Storage(StorageItem),
}

/// 바뀌면 바로 새로 고치되, 1초에 한 번까지만 한다. 나머지는 `Tick`에 몰아서 한다.
#[derive(Default)]
struct Throttle {
    stale: bool,
    spent: bool,
}

impl Throttle {
    fn take(&mut self, tick: bool) -> bool {
        self.spent &= !tick;
        let go = self.stale && !self.spent;
        if go {
            self.stale = false;
            self.spent = !tick;
        }
        go
    }
}

struct Lost {
    url: String,
    selector: String,
    in_styles: bool,
    viewing: bool,
    tries: u8,
}

#[derive(Default)]
pub(super) struct Live {
    /// 내용을 요청했고 아직 열리지 않은 것.
    pub opening: Option<Viewing>,
    viewing: Option<Viewing>,
    asked: Option<ExportItem>,
    content: Throttle,
    styles: Throttle,
    tabs_stale: bool,
    tabs_pending: bool,
    lost: Option<Lost>,
    restoring: bool,
}

impl Live {
    pub fn content_changed(&mut self) {
        self.content.stale = true;
    }

    pub fn page_changed(&mut self) {
        self.content.stale |= matches!(self.viewing, Some(Viewing::Node(_)));
        self.styles.stale = true;
    }

    /// 방금 받은 탭 목록을 띄웠다.
    pub fn tabs_listed(&mut self) {
        self.tabs_stale = false;
        self.tabs_pending = false;
    }

    pub fn tabs_changed(&mut self) {
        self.tabs_stale = true;
    }

    pub fn show(&mut self, viewing: Option<Viewing>) {
        self.viewing = viewing;
        self.asked = None;
        self.content = Throttle::default();
    }

    pub fn shows_storage(&self) -> bool {
        matches!(self.viewing, Some(Viewing::Storage(_)))
    }
}

impl App {
    pub(super) fn sync_live(&mut self, tick: bool, effects: &mut Vec<Effect>) {
        let styles_shown = self.shows_styles();
        // 창 크기처럼 이벤트 없이 바뀌는 값도 있다.
        self.live.styles.stale |= tick;
        if styles_shown && self.mode == Mode::Normal && !self.styles_pending && self.live.styles.take(tick) {
            self.styled = None;
        }

        match &self.popup {
            Some(Popup::Tabs { .. }) if self.live.tabs_stale && !self.live.tabs_pending => {
                self.live.tabs_stale = false;
                self.live.tabs_pending = true;
                effects.push(Effect::RefreshTabs);
            }
            Some(Popup::Output { .. } | Popup::Code(_) | Popup::Debug { .. })
                if self.live.asked.is_none() =>
            {
                let item = match &self.live.viewing {
                    Some(Viewing::Node(node)) => Some(ExportItem::OuterHtml(*node)),
                    Some(Viewing::Source(resource)) => Some(self.source_item(resource.clone())),
                    _ => None,
                };
                if let Some(item) = item.filter(|_| self.target.is_some() && self.live.content.take(tick)) {
                    self.live.asked = Some(item.clone());
                    effects.push(Effect::Refresh(item));
                }
            }
            Some(Popup::Output { .. } | Popup::Code(_) | Popup::Debug { .. }) => {}
            _ => self.live.viewing = None,
        }
        if tick {
            self.settle_steps();
            effects.extend(self.restore());
        }
    }

    pub(super) fn on_refreshed(&mut self, item: ExportItem, result: Result<String, String>) {
        if self.live.asked.as_ref() != Some(&item) {
            return;
        }
        self.live.asked = None;
        // 새로고침하는 동안에는 잠시 가져올 수 없다. 보던 내용을 그대로 둔다.
        if let Ok(text) = result {
            self.replace_output(text);
        }
    }

    fn replace_output(&mut self, text: String) {
        let (width, page) = (self.size.0.into(), self.page());
        if let Some(code) = self.code_mut() {
            if code.text != text {
                code.set_text(text);
                code.keep_top(page);
            }
            return;
        }
        if let Some(Popup::Output { pager }) = &mut self.popup
            && pager.text != text
        {
            pager.text = text;
            pager.layout(width);
            pager.scroll_by(0, page);
        }
    }

    pub(super) fn follow_storage_value(&mut self) {
        let Some(Viewing::Storage(shown)) = &self.live.viewing else { return };
        let same = |i: &&StorageItem| (i.area, &i.key, &i.scope) == (shown.area, &shown.key, &shown.scope);
        let items =
            self.storage.iter().filter_map(|r| if let StorageRow::Item(i) = r { Some(i) } else { None });
        if let Some(item) = items.into_iter().find(same) {
            self.replace_output(pretty_json(&item.value).unwrap_or_else(|| item.value.clone()));
        }
    }

    /// 보던 순서와 고른 탭을 지키면서 목록만 바꾼다.
    pub(super) fn on_tabs_refreshed(&mut self, mut found: Vec<Target>) {
        self.live.tabs_pending = false;
        let Some(Popup::Tabs { targets, cursor, .. }) = &mut self.popup else { return };
        let chosen = targets.get(*cursor).map(|t| t.id.clone());
        found.sort_by_key(|t| targets.iter().position(|old| old.id == t.id).unwrap_or(usize::MAX));
        *targets = found;
        let last = targets.len().saturating_sub(1);
        let at = targets.iter().position(|t| Some(&t.id) == chosen.as_ref());
        *cursor = at.unwrap_or((*cursor).min(last));
        if targets.is_empty() {
            self.popup = None;
            self.error("열린 탭이 없습니다");
        }
    }

    // --- 새로고침한 뒤 선택 되찾기 ---

    /// 문서가 사라지기 전에 선택한 요소를 기억한다.
    pub(super) fn remember_selection(&mut self) {
        // 새 문서에서는 같은 번호가 다른 노드를 가리킬 수 있다.
        let viewing = self.live.viewing.take_if(|v| matches!(v, Viewing::Node(_))).is_some();
        self.live.asked = None;
        let Some(selector) = self.dom.selector(self.dom.outermost(self.dom.selected)) else { return };
        let in_styles = [&self.popup, &self.under].iter().any(|p| matches!(p, Some(Popup::Styles { .. })));
        if selector == "html" && !in_styles && !viewing {
            return;
        }
        let url = self.document_url.clone();
        self.live.lost = Some(Lost { url, selector, in_styles, viewing, tries: TRIES });
    }

    pub(super) fn restore(&mut self) -> Option<Effect> {
        let root = self.dom.root()?;
        let lost = self.live.lost.as_mut().filter(|_| !self.live.restoring)?;
        // 사용자가 다른 요소를 골랐거나 다른 페이지로 갔으면 그만둔다.
        let moved = self.dom.selector(self.dom.selected).is_some_and(|s| s != "html");
        if moved || lost.tries == 0 || lost.url != self.document_url {
            self.live.lost = None;
            return None;
        }
        lost.tries -= 1;
        self.live.restoring = true;
        Some(Effect::Restore { root, selector: lost.selector.clone() })
    }

    pub(super) fn on_restored(&mut self, node: Option<NodeId>) {
        self.live.restoring = false;
        let moved = self.dom.selector(self.dom.selected).is_none_or(|s| s != "html");
        let Some(node) = node.filter(|n| !moved && self.dom.contains(*n)) else { return };
        let Some(lost) = self.live.lost.take() else { return };
        self.select_hit(node);
        if lost.viewing && matches!(self.popup, Some(Popup::Output { .. })) {
            self.live.show(Some(Viewing::Node(node)));
            self.live.content_changed();
        }
        if lost.in_styles && self.view == View::Elements && self.popup.is_none() && self.mode == Mode::Normal
        {
            self.open_styles();
        }
    }
}
