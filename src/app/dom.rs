use std::cell::OnceCell;
use std::collections::HashMap;

use serde_json::Value;

use crate::cdp::tab::{frame_of_node, tagged};
use crate::text::readable_url;

pub type NodeId = i64;

const ELEMENT: i64 = 1;
const TEXT: i64 = 3;
const COMMENT: i64 = 8;
const DOCUMENT: i64 = 9;
const DOCTYPE: i64 = 10;

/// 라벨 안의 값 하나에서 보여 줄 글자 수. 인라인 스크립트나 data URL이 통째로 들어오는 것을 막는다.
const MAX_VALUE: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fold {
    Leaf,
    Closed,
    Open,
}

#[derive(Debug)]
pub struct Row {
    pub node: NodeId,
    pub depth: usize,
    pub fold: Fold,
    pub label: String,
}

#[derive(Debug, PartialEq)]
pub enum DomChange {
    None,
    Updated,
    /// 속성을 다시 받아야 하는 노드.
    StaleAttributes(Vec<NodeId>),
    Reload,
}

#[derive(Default)]
struct Node {
    parent: Option<NodeId>,
    kind: i64,
    name: String,
    value: String,
    attributes: Vec<(String, String)>,
    /// 아직 받지 않았으면 `None`.
    children: Option<Vec<NodeId>>,
    child_count: usize,
    /// 섀도 루트와, iframe 안의 문서.
    roots: Vec<NodeId>,
    /// iframe이 띄우는 프레임의 id.
    frame: Option<String>,
    open: bool,
}

#[derive(Default)]
pub struct DomTree {
    nodes: HashMap<NodeId, Node>,
    root: NodeId,
    /// 다른 프로세스에서 도는 iframe의 문서. `<iframe>`보다 먼저 올 수 있다.
    frames: HashMap<String, NodeId>,
    rows: OnceCell<Vec<Row>>,
    pub selected: NodeId,
}

impl DomTree {
    pub fn from_document(root: &Value) -> DomTree {
        let mut tree = DomTree::default();
        tree.load(root);
        tree
    }

    /// 탭의 문서를 바꾼다. 다른 프로세스에서 온 iframe의 문서는 남긴다.
    pub fn load(&mut self, root: &Value) {
        self.reset();
        self.root = self.insert(root, None).unwrap_or_default();
        let is_html = |n: &&NodeId| self.nodes.get(n).is_some_and(|n| n.kind == ELEMENT);
        let children = self.nodes.get(&self.root).and_then(|n| n.children.as_ref());
        self.selected = children.and_then(|c| c.iter().find(is_html)).copied().unwrap_or_default();
    }

    pub fn reset(&mut self) {
        self.nodes.retain(|id, _| frame_of_node(*id) > 0);
        for root in self.frames.values() {
            if let Some(root) = self.nodes.get_mut(root)
                && root.parent.is_some_and(|p| frame_of_node(p) == 0)
            {
                root.parent = None;
            }
        }
        (self.root, self.selected) = (0, 0);
        self.rows.take();
    }

    pub fn apply(&mut self, method: &str, params: &Value) -> DomChange {
        self.try_apply(method, params).unwrap_or(DomChange::None)
    }

    fn try_apply(&mut self, method: &str, params: &Value) -> Option<DomChange> {
        let id = |key: &str| params[key].as_i64();
        let text = |key: &str| params[key].as_str().map(String::from);
        match method {
            "DOM.documentUpdated" => return Some(DomChange::Reload),
            "DOM.frameDocument" => {
                let frame = text("frameId")?;
                self.drop_frame(&frame);
                let root = self.insert(&params["root"], None)?;
                let mut nodes = self.nodes.iter();
                let outside = |id: &NodeId| frame_of_node(*id) != frame_of_node(root);
                let owner = nodes.find(|(id, n)| n.frame.as_ref() == Some(&frame) && outside(id));
                let owner = owner.map(|(id, _)| *id);
                self.frames.insert(frame, root);
                if let Some(owner) = owner {
                    self.nodes.get_mut(&owner)?.roots.push(root);
                    self.nodes.get_mut(&root)?.parent = Some(owner);
                }
            }
            "DOM.frameGone" => {
                let frame = text("frameId")?;
                // 같은 iframe이 이미 다른 프로세스로 옮겨 갔으면 새 문서를 지우지 않는다.
                let root = *self.frames.get(&frame)?;
                if Some(frame_of_node(root)) != params["session"].as_u64() {
                    return None;
                }
                self.drop_frame(&frame);
            }
            "DOM.setChildNodes" => {
                let parent = id("parentId")?;
                for child in self.nodes.get_mut(&parent)?.children.take().unwrap_or_default() {
                    self.remove(child);
                }
                let nodes = params["nodes"].as_array()?;
                let children = nodes.iter().filter_map(|n| self.insert(n, Some(parent))).collect();
                self.nodes.get_mut(&parent)?.children = Some(children);
            }
            "DOM.childNodeInserted" => {
                let parent = id("parentNodeId")?;
                self.nodes.get(&parent)?;
                let child = self.insert(&params["node"], Some(parent))?;
                let children = self.nodes.get_mut(&parent)?.children.get_or_insert_default();
                let previous = id("previousNodeId")?;
                let at = match previous {
                    0 => 0,
                    _ => children.iter().position(|c| *c == previous).map_or(children.len(), |n| n + 1),
                };
                children.insert(at, child);
            }
            "DOM.childNodeRemoved" => {
                let (parent, child) = (id("parentNodeId")?, id("nodeId")?);
                self.nodes.get_mut(&parent)?.children.as_mut()?.retain(|c| *c != child);
                self.remove(child);
            }
            "DOM.shadowRootPushed" => {
                let host = id("hostId")?;
                self.nodes.get(&host)?;
                if !is_user_agent(&params["root"]) {
                    let root = self.insert(&params["root"], Some(host))?;
                    self.nodes.get_mut(&host)?.roots.push(root);
                }
            }
            "DOM.shadowRootPopped" => {
                let (host, root) = (id("hostId")?, id("rootId")?);
                self.nodes.get_mut(&host)?.roots.retain(|r| *r != root);
                self.remove(root);
            }
            "DOM.childNodeCountUpdated" => {
                let count = params["childNodeCount"].as_u64()? as usize;
                let node = self.nodes.get_mut(&id("nodeId")?)?;
                node.child_count = count;
            }
            "DOM.attributeModified" => {
                let (name, value) = (text("name")?, text("value")?);
                let attributes = &mut self.nodes.get_mut(&id("nodeId")?)?.attributes;
                match attributes.iter_mut().find(|a| a.0 == name) {
                    Some(attribute) => attribute.1 = value,
                    None => attributes.push((name, value)),
                }
            }
            "DOM.attributeRemoved" => {
                let name = text("name")?;
                self.nodes.get_mut(&id("nodeId")?)?.attributes.retain(|a| a.0 != name);
            }
            "DOM.characterDataModified" => {
                self.nodes.get_mut(&id("nodeId")?)?.value = text("characterData")?;
            }
            "DOM.inlineStyleInvalidated" => {
                let ids = params["nodeIds"].as_array()?.iter().filter_map(Value::as_i64);
                let known: Vec<_> = ids.filter(|id| self.nodes.contains_key(id)).collect();
                return (!known.is_empty()).then_some(DomChange::StaleAttributes(known));
            }
            _ => return None,
        }
        self.rows.take();
        Some(DomChange::Updated)
    }

    pub fn set_attributes(&mut self, id: NodeId, flat: &Value) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.attributes = attribute_pairs(flat);
            self.rows.take();
        }
    }

    pub fn rows(&self) -> &[Row] {
        self.rows.get_or_init(|| self.build_rows())
    }

    /// `id`의 행. 보이지 않는 노드면 화면에 있는 가장 가까운 조상의 행.
    pub fn row_of(&self, id: NodeId) -> Option<usize> {
        let mut id = Some(id);
        while let Some(current) = id {
            let row = self.rows().iter().position(|r| r.node == current);
            if row.is_some() {
                return row;
            }
            id = self.nodes.get(&current)?.parent;
        }
        None
    }

    /// 노드를 펼친다. `true`면 자식을 브라우저에서 받아와야 한다.
    pub fn expand(&mut self, id: NodeId) -> bool {
        let Some(node) = self.nodes.get_mut(&id) else { return false };
        node.open = true;
        self.rows.take();
        node.children.is_none() && node.child_count > 0
    }

    /// 펼친 iframe에서, 아직 내용을 받지 않은 문서.
    pub fn unloaded_document(&self, id: NodeId) -> Option<NodeId> {
        let unloaded = |id: &&NodeId| self.nodes.get(id).is_some_and(|n| n.children.is_none());
        self.nodes.get(&id)?.roots.iter().find(unloaded).copied()
    }

    /// 노드가 든 iframe의 id. 탭의 문서에 있으면 `None`.
    pub fn frame_of(&self, id: NodeId) -> Option<String> {
        let mut next = Some(id);
        while let Some(id) = next {
            let node = self.nodes.get(&id)?;
            if let Some(owner) = node.parent.filter(|_| node.kind == DOCUMENT) {
                let frame = self.nodes.get(&owner)?.frame.as_ref()?;
                return Some(tagged(frame_of_node(id), frame));
            }
            next = node.parent;
        }
        None
    }

    /// 다른 프로세스에서 도는 iframe인지.
    pub fn is_outside(&self, frame: &str) -> bool {
        self.frames.contains_key(frame)
    }

    /// iframe 안의 노드면 탭의 문서에서 그것을 품은 `<iframe>`.
    pub fn outermost(&self, id: NodeId) -> NodeId {
        let (mut next, mut found) = (Some(id), id);
        while let Some(node) = next.and_then(|id| self.nodes.get(&id)) {
            if let Some(owner) = node.parent.filter(|_| node.kind == DOCUMENT) {
                found = owner;
            }
            next = node.parent;
        }
        found
    }

    fn drop_frame(&mut self, frame: &str) {
        let Some(root) = self.frames.remove(frame) else { return };
        self.rows.take();
        if let Some(owner) = self.nodes.get(&root).and_then(|n| n.parent)
            && let Some(owner) = self.nodes.get_mut(&owner)
        {
            owner.roots.retain(|r| *r != root);
        }
        self.remove(root);
    }

    pub fn collapse(&mut self, id: NodeId) {
        if let Some(node) = self.nodes.get_mut(&id) {
            node.open = false;
            self.rows.take();
        }
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes.get(&id)?.parent.filter(|p| *p != self.root)
    }

    pub fn root(&self) -> Option<NodeId> {
        self.nodes.contains_key(&self.root).then_some(self.root)
    }

    /// 새 규칙에 쓸 만한 `태그.클래스`나 `#id`.
    pub fn simple_selector(&self, id: NodeId) -> Option<String> {
        let node = self.nodes.get(&self.element_for(id)?)?;
        let attribute = |name: &str| node.attributes.iter().find(|a| a.0 == name).map_or("", |a| &a.1);
        if !attribute("id").is_empty() {
            return Some(format!("#{}", css_escape(attribute("id"))));
        }
        let classes = attribute("class").split_whitespace().map(|c| format!(".{}", css_escape(c)));
        Some(css_escape(&node.name) + &classes.collect::<String>())
    }

    /// 부모와, 화면에 보이는 형제 중 몇 번째인지.
    pub fn place(&self, id: NodeId) -> Option<(NodeId, usize)> {
        let parent = self.nodes.get(&id)?.parent?;
        Some((parent, self.visible_children(parent).position(|c| c == id)?))
    }

    /// `index`번째 자식. 모자라면 마지막 자식, 없으면 부모.
    pub fn child_near(&self, parent: NodeId, index: usize) -> Option<NodeId> {
        let children = self.visible_children(parent).take(index + 1);
        children.last().or_else(|| (self.contains(parent) && parent != self.root).then_some(parent))
    }

    /// `id`가 보이도록 조상을 모두 펼친다. 모르는 노드면 `false`.
    pub fn reveal(&mut self, id: NodeId) -> bool {
        let known = self.nodes.contains_key(&id);
        let mut next = self.nodes.get(&id).and_then(|n| n.parent);
        while let Some(node) = next.and_then(|p| self.nodes.get_mut(&p)) {
            node.open = true;
            next = node.parent;
        }
        self.rows.take();
        known
    }

    pub fn element_for(&self, id: NodeId) -> Option<NodeId> {
        let mut id = id;
        while self.nodes.get(&id)?.kind != ELEMENT {
            id = self.nodes[&id].parent?;
        }
        Some(id)
    }

    pub fn selector(&self, id: NodeId) -> Option<String> {
        let mut steps = Vec::new();
        let mut next = self.element_for(id);
        while let Some(id) = next {
            let node = &self.nodes[&id];
            if node.kind != ELEMENT {
                break;
            }
            if let Some((_, value)) = node.attributes.iter().find(|a| a.0 == "id" && !a.1.is_empty()) {
                steps.push(format!("#{}", css_escape(value)));
                break;
            }
            let siblings = node.parent.and_then(|p| self.nodes.get(&p)?.children.as_ref());
            let same_tag: Vec<_> = siblings
                .into_iter()
                .flatten()
                .filter(|s| self.nodes.get(s).is_some_and(|s| s.kind == ELEMENT && s.name == node.name))
                .collect();
            let position = same_tag.iter().position(|s| **s == id).filter(|_| same_tag.len() > 1);
            steps.push(match position {
                Some(n) => format!("{}:nth-of-type({})", css_escape(&node.name), n + 1),
                None => css_escape(&node.name),
            });
            next = node.parent;
        }
        steps.reverse();
        (!steps.is_empty()).then(|| steps.join(" > "))
    }

    fn insert(&mut self, json: &Value, parent: Option<NodeId>) -> Option<NodeId> {
        let id = json["nodeId"].as_i64()?;
        let mut insert_all = |key: &str| {
            let list = json[key].as_array()?;
            let list = list.iter().filter(|v| !is_user_agent(v));
            Some(list.filter_map(|v| self.insert(v, Some(id))).collect::<Vec<_>>())
        };
        let children = insert_all("children");
        let mut roots = insert_all("shadowRoots").unwrap_or_default();
        roots.extend(self.insert(&json["contentDocument"], Some(id)));
        let kind = json["nodeType"].as_i64()?;
        let frame = json["frameId"].as_str().map(String::from);
        // 프레임의 문서와 `<html>`에도 같은 id가 있다. 바깥에서 온 노드만 부모가 된다.
        let outside = |root: &NodeId| frame_of_node(*root) != frame_of_node(id);
        if let Some(root) = frame.as_ref().and_then(|f| self.frames.get(f)).copied().filter(outside)
            && let Some(document) = self.nodes.get_mut(&root)
        {
            document.parent = Some(id);
            roots.push(root);
        }
        let text = |key: &str| json[key].as_str().unwrap_or_default();
        let name = match json["shadowRootType"].as_str() {
            Some(mode) => format!("#shadow-root ({mode})"),
            None if text("localName").is_empty() => text("nodeName").into(),
            None => text("localName").into(),
        };
        let node = Node {
            parent,
            kind,
            open: kind == DOCUMENT || matches!(name.as_str(), "html" | "body"),
            name,
            value: text(if kind == DOCUMENT { "documentURL" } else { "nodeValue" }).into(),
            attributes: attribute_pairs(&json["attributes"]),
            children,
            child_count: json["childNodeCount"].as_u64().unwrap_or_default() as usize,
            roots,
            frame,
        };
        self.nodes.insert(id, node);
        Some(id)
    }

    fn remove(&mut self, id: NodeId) {
        let top = self.nodes.get(&id).and_then(|n| n.parent);
        let mut stack = vec![id];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.remove(&id) {
                for child in node.children.into_iter().flatten().chain(node.roots) {
                    match self.nodes.get_mut(&child) {
                        // `<iframe>`이 다시 들어오면 이어 붙인다.
                        Some(root) if self.frames.values().any(|r| *r == child) => root.parent = None,
                        _ => stack.push(child),
                    }
                }
            }
            if self.selected == id {
                self.selected = top.unwrap_or_default();
            }
        }
    }

    fn build_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut stack: Vec<_> = self.visible_children(self.root).map(|id| (id, 0)).collect();
        stack.reverse();
        while let Some((id, depth)) = stack.pop() {
            let node = &self.nodes[&id];
            let inline = self.inline_text(node);
            let has_children = inline.is_none()
                && (node.children.is_none() && node.child_count > 0
                    || self.visible_children(id).next().is_some());
            let fold = match (has_children, node.open) {
                (false, _) => Fold::Leaf,
                // 펼쳐 두었어도 내용을 받기 전이면 접힌 것으로 보인다.
                (true, open) => match open && self.visible_children(id).next().is_some() {
                    true => Fold::Open,
                    false => Fold::Closed,
                },
            };
            rows.push(Row { node: id, depth, fold, label: label(node, inline) });
            if fold == Fold::Open {
                let start = stack.len();
                stack.extend(self.visible_children(id).map(|c| (c, depth + 1)));
                stack[start..].reverse();
            }
        }
        rows
    }

    fn visible_children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let node = self.nodes.get(&id);
        let children = node.into_iter().flat_map(|n| n.children.iter().flatten());
        let roots = node.into_iter().flat_map(|n| &n.roots);
        roots.chain(children).copied().filter(|c| !self.is_blank(*c))
    }

    fn is_blank(&self, id: NodeId) -> bool {
        self.nodes.get(&id).is_none_or(|n| n.kind == TEXT && n.value.trim().is_empty())
    }

    /// 자식이 텍스트 하나뿐이면 `<h1>제목</h1>`처럼 한 줄로 보여 준다.
    fn inline_text(&self, node: &Node) -> Option<&str> {
        let [child] = node.children.as_deref()? else { return None };
        let child = self.nodes.get(child)?;
        let inline = node.kind == ELEMENT && node.roots.is_empty() && child.kind == TEXT;
        (inline && !child.value.trim().is_empty()).then_some(child.value.as_str())
    }
}

fn is_user_agent(json: &Value) -> bool {
    json["shadowRootType"] == "user-agent"
}

fn attribute_pairs(flat: &Value) -> Vec<(String, String)> {
    let flat: Vec<_> = flat.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    flat.as_chunks().0.iter().map(|[name, value]| (name.to_string(), value.to_string())).collect()
}

fn label(node: &Node, inline: Option<&str>) -> String {
    match node.kind {
        ELEMENT => {
            let mut out = format!("<{}", node.name);
            for (name, value) in &node.attributes {
                out.push(' ');
                out.push_str(name);
                if !value.is_empty() {
                    out.push_str(&format!("=\"{}\"", shorten(value)));
                }
            }
            out.push('>');
            if let Some(text) = inline {
                out.push_str(&format!("{}</{}>", shorten(text), node.name));
            }
            out
        }
        TEXT => format!("\"{}\"", shorten(&node.value)),
        COMMENT => format!("<!-- {} -->", shorten(&node.value)),
        DOCTYPE => format!("<!DOCTYPE {}>", node.name),
        DOCUMENT => format!("#document {}", shorten(&readable_url(&node.value))),
        _ => node.name.clone(),
    }
}

/// 공백을 하나로 줄이고 `MAX_VALUE` 글자에서 자른다.
fn shorten(s: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    for c in s.trim().chars() {
        let c = if c.is_whitespace() { ' ' } else { c };
        if c == ' ' && out.ends_with(' ') {
            continue;
        }
        if count == MAX_VALUE {
            out.push('…');
            break;
        }
        out.push(c);
        count += 1;
    }
    out
}

/// CSSOM의 `CSS.escape`.
fn css_escape(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        let leads = i == 0 || i == 1 && s.starts_with('-');
        match c {
            '\0' => out.push('\u{fffd}'),
            '\u{1}'..='\u{1f}' | '\u{7f}' => out.push_str(&format!("\\{:x} ", c as u32)),
            '0'..='9' if leads => out.push_str(&format!("\\{:x} ", c as u32)),
            '-' if s.len() == 1 => out.push_str("\\-"),
            '-' | '_' | '\u{80}'.. => out.push(c),
            c if c.is_ascii_alphanumeric() => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `n`번 세션에서 온 노드의 id.
    fn other(n: i64, id: i64) -> i64 {
        n << 32 | id
    }

    fn iframe(id: NodeId, frame: &str) -> Value {
        let mut v = el(id, "iframe", &[], vec![]);
        v["frameId"] = frame.into();
        v
    }

    fn document(id: NodeId, url: &str, children: Vec<Value>) -> Value {
        json!({ "nodeId": id, "nodeType": 9, "nodeName": "#document", "localName": "", "documentURL": url,
            "childNodeCount": children.len(), "children": children })
    }

    #[test]
    fn shows_documents_inside_iframes() {
        let mut same = iframe(5, "S");
        same["contentDocument"] = document(6, "http://a/in", vec![]);
        same["contentDocument"]["childNodeCount"] = 1.into();
        same["contentDocument"].as_object_mut().unwrap().remove("children");
        let mut tree = page(vec![same]);
        assert_eq!(body(&tree), ["  +<iframe>"]);
        assert!(!tree.expand(5) && tree.unloaded_document(5) == Some(6));
        let html = el(7, "html", &[], vec![el(8, "p", &[], vec![])]);
        tree.apply("DOM.setChildNodes", &json!({ "parentId": 6, "nodes": [html] }));
        assert_eq!(body(&tree), ["  -<iframe>", "   -#document http://a/in", "    -<html>", "      <p>"]);
        assert_eq!((tree.frame_of(8).as_deref(), tree.frame_of(5), tree.outermost(8)), (Some("S"), None, 5));
        assert_eq!(tree.selector(8).as_deref(), Some("html > p"));
    }

    #[test]
    fn joins_iframes_from_other_processes() {
        let mut tree = page(vec![]);
        let doc = |n| {
            let mut doc = document(other(n, 1), "http://b/", vec![el(other(n, 2), "html", &[], vec![])]);
            doc["frameId"] = "X".into();
            doc["children"][0]["frameId"] = "X".into();
            doc
        };
        // `<iframe>`보다 문서가 먼저 와도 된다.
        tree.apply("DOM.frameDocument", &json!({ "frameId": "X", "root": doc(1) }));
        tree.apply(
            "DOM.childNodeInserted",
            &json!({ "parentNodeId": 4, "previousNodeId": 0, "node": iframe(5, "X") }),
        );
        tree.expand(5);
        let shown = ["  -<iframe>", "   -#document http://b/", "     <html>"];
        assert_eq!(body(&tree), shown);
        assert_eq!(tree.frame_of(other(1, 2)).as_deref(), Some("f1#X"));
        tree.selected = other(1, 2);

        // 문서를 다시 받아도 iframe의 문서는 남는다.
        let html = el(3, "html", &[], vec![el(4, "body", &[], vec![iframe(9, "X")])]);
        tree.load(&document(1, "", vec![json!({ "nodeId": 2, "nodeType": 10 }), html]));
        tree.expand(9);
        assert_eq!(body(&tree), shown);

        // 다른 프로세스로 옮겨 간 뒤에 온 이전 세션의 끝은 무시한다.
        tree.selected = other(1, 2);
        tree.apply("DOM.frameDocument", &json!({ "frameId": "X", "root": doc(2) }));
        assert_eq!(tree.selected, 9);
        tree.apply("DOM.frameGone", &json!({ "frameId": "X", "session": 1 }));
        assert_eq!(body(&tree), shown);
        // 새 문서를 기다리는 동안 온 이벤트가 이전 문서에 붙지 않는다.
        tree.apply("DOM.frameDocument", &json!({ "frameId": "X", "root": null }));
        assert_eq!(body(&tree), ["   <iframe>"]);
        let again = el(other(2, 9), "div", &[], vec![el(other(2, 2), "html", &[], vec![])]);
        let event = json!({ "parentNodeId": other(2, 2), "previousNodeId": 0, "node": again });
        assert_eq!(tree.apply("DOM.childNodeInserted", &event), DomChange::None);
        tree.apply("DOM.frameDocument", &json!({ "frameId": "X", "root": doc(2) }));
        assert_eq!(body(&tree), shown);
        tree.apply("DOM.frameGone", &json!({ "frameId": "X", "session": 2 }));
        assert_eq!(body(&tree), ["   <iframe>"]);
        assert_eq!(tree.nodes.len(), 5);
    }

    fn el(id: NodeId, name: &str, attrs: &[&str], children: Vec<Value>) -> Value {
        json!({ "nodeId": id, "nodeType": 1, "nodeName": name.to_uppercase(), "localName": name, "nodeValue": "",
            "childNodeCount": children.len(), "children": children, "attributes": attrs })
    }

    fn text(id: NodeId, value: &str) -> Value {
        json!({ "nodeId": id, "nodeType": 3, "nodeName": "#text", "localName": "", "nodeValue": value })
    }

    /// 자식이 있지만 아직 받지 않은 요소.
    fn unloaded(id: NodeId, name: &str, count: usize) -> Value {
        let mut v = el(id, name, &[], vec![]);
        v["childNodeCount"] = count.into();
        v.as_object_mut().unwrap().remove("children");
        v
    }

    fn page(body: Vec<Value>) -> DomTree {
        let html = el(3, "html", &[], vec![el(4, "body", &[], body)]);
        DomTree::from_document(&json!({ "nodeId": 1, "nodeType": 9, "nodeName": "#document", "localName": "",
            "nodeValue": "", "childNodeCount": 2, "children": [
                { "nodeId": 2, "nodeType": 10, "nodeName": "html", "localName": "", "nodeValue": "" }, html] }))
    }

    /// `들여쓰기 + 접힘 표시 + 라벨`로 그린 화면. body 안쪽만 본다.
    fn body(tree: &DomTree) -> Vec<String> {
        all(tree).split_off(3)
    }

    fn all(tree: &DomTree) -> Vec<String> {
        let draw = |r: &Row| {
            let mark = match r.fold {
                Fold::Leaf => ' ',
                Fold::Closed => '+',
                Fold::Open => '-',
            };
            format!("{}{mark}{}", " ".repeat(r.depth), r.label)
        };
        tree.rows().iter().map(draw).collect()
    }

    #[test]
    fn draws_document() {
        let tree = page(vec![el(5, "main", &["id", "app", "hidden", ""], vec![el(6, "p", &[], vec![])])]);
        assert_eq!(all(&tree), [" <!DOCTYPE html>", "-<html>", " -<body>", "  +<main id=\"app\" hidden>"]);
        assert_eq!(tree.selected, 3);
    }

    #[test]
    fn draws_node_kinds() {
        let mut host = el(9, "x-card", &[], vec![]);
        host["shadowRoots"] = json!([
            { "nodeId": 10, "nodeType": 11, "nodeName": "#document-fragment", "localName": "", "nodeValue": "",
              "childNodeCount": 1, "shadowRootType": "open" },
            { "nodeId": 11, "nodeType": 11, "nodeName": "#document-fragment", "localName": "", "nodeValue": "",
              "childNodeCount": 1, "shadowRootType": "user-agent" }]);
        let mut tree = page(vec![
            text(5, "\n   "),
            text(6, "  안녕\n  하세요 "),
            json!({ "nodeId": 7, "nodeType": 8, "nodeName": "#comment", "localName": "", "nodeValue": " 주석 " }),
            el(8, "h1", &[], vec![text(12, " 제목 ")]),
            host,
        ]);
        assert!(!tree.expand(9));
        assert_eq!(
            body(&tree),
            [
                "   \"안녕 하세요\"",
                "   <!-- 주석 -->",
                "   <h1>제목</h1>",
                "  -<x-card>",
                "   +#shadow-root (open)"
            ]
        );
    }

    #[test]
    fn shortens_long_values() {
        let long = "가".repeat(100_000);
        let tree = page(vec![el(5, "script", &["src", &long], vec![text(6, &long)])]);
        let label = &tree.rows()[3].label;
        assert!(label.chars().count() < 500 && label.contains('…'));
    }

    #[test]
    fn expand_requests_missing_children() {
        let mut tree = page(vec![unloaded(5, "ul", 2), unloaded(6, "br", 0)]);
        assert_eq!(body(&tree), ["  +<ul>", "   <br>"]);
        assert!(tree.expand(5));
        assert!(!tree.expand(6));
        let nodes = json!({ "parentId": 5, "nodes": [unloaded(7, "li", 0), unloaded(8, "li", 0)] });
        assert_eq!(tree.apply("DOM.setChildNodes", &nodes), DomChange::Updated);
        assert_eq!(body(&tree), ["  -<ul>", "    <li>", "    <li>", "   <br>"]);
        tree.collapse(5);
        assert_eq!(body(&tree), ["  +<ul>", "   <br>"]);
        assert!(!tree.expand(5));
    }

    #[test]
    fn applies_mutations() {
        let mut tree = page(vec![el(5, "p", &["class", "a"], vec![]), text(6, "old")]);
        let steps = [
            (
                "DOM.childNodeInserted",
                json!({ "parentNodeId": 4, "previousNodeId": 0, "node": unloaded(7, "i", 0) }),
            ),
            (
                "DOM.childNodeInserted",
                json!({ "parentNodeId": 4, "previousNodeId": 5, "node": unloaded(8, "b", 0) }),
            ),
            ("DOM.attributeModified", json!({ "nodeId": 5, "name": "class", "value": "b" })),
            ("DOM.attributeModified", json!({ "nodeId": 5, "name": "id", "value": "x" })),
            ("DOM.characterDataModified", json!({ "nodeId": 6, "characterData": "new" })),
            ("DOM.childNodeCountUpdated", json!({ "nodeId": 8, "childNodeCount": 3 })),
        ];
        for (method, params) in steps {
            assert_eq!(tree.apply(method, &params), DomChange::Updated, "{method}");
        }
        assert_eq!(body(&tree), ["   <i>", "   <p class=\"b\" id=\"x\">", "  +<b>", "   \"new\""]);
        tree.apply("DOM.attributeRemoved", &json!({ "nodeId": 5, "name": "class" }));
        tree.apply("DOM.childNodeRemoved", &json!({ "parentNodeId": 4, "nodeId": 7 }));
        assert_eq!(body(&tree), ["   <p id=\"x\">", "  +<b>", "   \"new\""]);
        assert_eq!(tree.apply("DOM.documentUpdated", &json!({})), DomChange::Reload);
    }

    #[test]
    fn tracks_shadow_roots() {
        let mut tree = page(vec![el(5, "x-a", &[], vec![])]);
        let root = json!({ "nodeId": 6, "nodeType": 11, "nodeName": "#document-fragment", "localName": "",
            "nodeValue": "", "childNodeCount": 0, "shadowRootType": "closed" });
        tree.apply("DOM.shadowRootPushed", &json!({ "hostId": 5, "root": root }));
        tree.expand(5);
        assert_eq!(body(&tree), ["  -<x-a>", "    #shadow-root (closed)"]);
        tree.apply("DOM.shadowRootPopped", &json!({ "hostId": 5, "rootId": 6 }));
        assert_eq!(body(&tree), ["   <x-a>"]);
    }

    #[test]
    fn refreshes_style_attributes() {
        let mut tree = page(vec![el(5, "p", &[], vec![])]);
        let change = tree.apply("DOM.inlineStyleInvalidated", &json!({ "nodeIds": [5, 99] }));
        assert_eq!(change, DomChange::StaleAttributes(vec![5]));
        tree.set_attributes(5, &json!(["style", "color: red"]));
        assert_eq!(body(&tree), ["   <p style=\"color: red\">"]);
    }

    #[test]
    fn ignores_unknown_nodes() {
        let mut tree = page(vec![]);
        let before = all(&tree);
        for method in [
            "DOM.setChildNodes",
            "DOM.childNodeInserted",
            "DOM.childNodeRemoved",
            "DOM.attributeModified",
            "DOM.attributeRemoved",
            "DOM.characterDataModified",
            "DOM.childNodeCountUpdated",
            "DOM.shadowRootPushed",
            "DOM.shadowRootPopped",
            "DOM.inlineStyleInvalidated",
            "DOM.somethingNew",
        ] {
            let params = json!({ "nodeId": 99, "parentNodeId": 99, "parentId": 99, "hostId": 99, "nodeIds": [99],
                "node": text(100, "x"), "nodes": [text(100, "x")], "root": text(100, "x") });
            assert_eq!(tree.apply(method, &params), DomChange::None, "{method}");
            assert_eq!(tree.apply(method, &json!({})), DomChange::None, "{method}");
        }
        assert_eq!(all(&tree), before);
        assert!(!tree.expand(99) && !tree.reveal(99));
        assert_eq!((tree.parent(99), tree.element_for(99), tree.selector(99)), (None, None, None));
    }

    #[test]
    fn selection_moves_to_parent_when_removed() {
        let mut tree = page(vec![el(5, "ul", &[], vec![el(6, "li", &[], vec![el(7, "a", &[], vec![])])])]);
        tree.selected = 7;
        tree.apply("DOM.childNodeRemoved", &json!({ "parentNodeId": 5, "nodeId": 6 }));
        assert_eq!(tree.selected, 5);
        assert_eq!(tree.parent(7), None);
    }

    #[test]
    fn reveal_opens_ancestors() {
        let mut tree = page(vec![el(5, "ul", &[], vec![el(6, "li", &[], vec![el(7, "a", &[], vec![])])])]);
        assert_eq!(tree.row_of(7), Some(3), "a hidden node maps to its closest visible ancestor");
        assert!(tree.reveal(7));
        assert_eq!(body(&tree), ["  -<ul>", "   -<li>", "     <a>"]);
        assert_eq!(tree.row_of(7), Some(5));
        assert_eq!((tree.parent(7), tree.parent(3)), (Some(6), None));
    }

    #[test]
    fn inline_text_maps_to_its_element() {
        let tree = page(vec![el(5, "h1", &[], vec![text(6, "제목")])]);
        assert_eq!(tree.row_of(6), Some(3));
        assert_eq!(tree.element_for(6), Some(5));
        assert_eq!(tree.element_for(2), None);
    }

    #[test]
    fn selector_is_escaped_and_positional() {
        let button = el(8, "button", &[], vec![text(9, "사기"), el(10, "b", &[], vec![])]);
        let tree = page(vec![
            el(5, "main", &["id", "app"], vec![el(6, "div", &[], vec![]), el(7, "div", &[], vec![button])]),
            el(11, "p", &["id", "1a:b"], vec![]),
            el(12, "p", &["id", "-"], vec![]),
            el(13, "p", &["id", ""], vec![]),
        ]);
        let selector = |id| tree.selector(id).unwrap();
        assert_eq!(selector(8), "#app > div:nth-of-type(2) > button");
        assert_eq!(selector(9), selector(8));
        assert_eq!(selector(11), "#\\31 a\\:b");
        assert_eq!(selector(12), "#\\-");
        assert_eq!(selector(13), "html > body > p:nth-of-type(3)");
    }
}
