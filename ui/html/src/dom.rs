//! The page as a tree (docs/plans/browser.md, stage B1): a document
//! node, elements with their attributes, and text. Nodes live in one
//! vector and name each other by index, so the tree has no pointers and
//! a node can be moved by changing two lists.

use alloc::string::String;
use alloc::vec::Vec;

/// A node's place in [`Dom::nodes`].
pub type NodeId = usize;

/// The document node.
pub const ROOT: NodeId = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// Lower case.
    pub name: String,
    /// Names lower case, entities decoded, in the order written; the
    /// first of a repeated name is kept.
    pub attrs: Vec<(String, String)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn has(&self, name: &str) -> bool {
        self.attrs.iter().any(|(k, _)| k == name)
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id").filter(|v| !v.is_empty())
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split_ascii_whitespace()
    }

    pub fn set(&mut self, name: &str, value: &str) {
        match self.attrs.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = value.into(),
            None => self.attrs.push((name.into(), value.into())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Data {
    Document,
    Element(Element),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: Data,
}

/// A page's tree. Node 0 is the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dom {
    pub nodes: Vec<Node>,
}

impl Default for Dom {
    fn default() -> Self {
        Dom::new()
    }
}

impl Dom {
    pub fn new() -> Dom {
        Dom {
            nodes: alloc::vec![Node {
                parent: None,
                children: Vec::new(),
                data: Data::Document,
            }],
        }
    }

    /// A new node, in no tree yet.
    pub fn create(&mut self, data: Data) -> NodeId {
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data,
        });
        self.nodes.len() - 1
    }

    pub fn create_element(&mut self, name: &str, attrs: Vec<(String, String)>) -> NodeId {
        let mut kept: Vec<(String, String)> = Vec::with_capacity(attrs.len());
        for (k, v) in attrs {
            if !kept.iter().any(|(n, _)| *n == k) {
                kept.push((k, v));
            }
        }
        self.create(Data::Element(Element {
            name: name.into(),
            attrs: kept,
        }))
    }

    /// Takes `child` out of its parent, if it has one.
    pub fn detach(&mut self, child: NodeId) {
        if let Some(p) = self.nodes[child].parent.take() {
            self.nodes[p].children.retain(|&c| c != child);
        }
    }

    /// Makes `child` the last child of `parent`.
    pub fn append(&mut self, parent: NodeId, child: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
    }

    /// Puts `child` into `parent` before `before` (at the end when
    /// `before` is not a child of `parent`).
    pub fn insert_before(&mut self, parent: NodeId, child: NodeId, before: NodeId) {
        self.detach(child);
        self.nodes[child].parent = Some(parent);
        let list = &mut self.nodes[parent].children;
        let at = list.iter().position(|&c| c == before).unwrap_or(list.len());
        list.insert(at, child);
    }

    /// Adds text at the end of `parent`, joined to text already there.
    pub fn append_text(&mut self, parent: NodeId, text: &str) {
        if let Some(&last) = self.nodes[parent].children.last()
            && let Data::Text(t) = &mut self.nodes[last].data
        {
            t.push_str(text);
            return;
        }
        let n = self.create(Data::Text(text.into()));
        self.append(parent, n);
    }

    /// Adds text into `parent` just before `before`, joined to text
    /// already there.
    pub fn insert_text_before(&mut self, parent: NodeId, text: &str, before: NodeId) {
        let list = &self.nodes[parent].children;
        let at = list.iter().position(|&c| c == before).unwrap_or(list.len());
        if at > 0 {
            let prev = list[at - 1];
            if let Data::Text(t) = &mut self.nodes[prev].data {
                t.push_str(text);
                return;
            }
        }
        let n = self.create(Data::Text(text.into()));
        self.insert_before(parent, n, before);
    }

    pub fn element(&self, id: NodeId) -> Option<&Element> {
        match &self.nodes[id].data {
            Data::Element(e) => Some(e),
            _ => None,
        }
    }

    pub fn element_mut(&mut self, id: NodeId) -> Option<&mut Element> {
        match &mut self.nodes[id].data {
            Data::Element(e) => Some(e),
            _ => None,
        }
    }

    /// The element's name; empty for text and the document.
    pub fn name(&self, id: NodeId) -> &str {
        self.element(id).map_or("", |e| e.name.as_str())
    }

    pub fn text(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].data {
            Data::Text(t) => Some(t),
            _ => None,
        }
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    /// The nearest element above `id` (not `id` itself).
    pub fn parent_element(&self, id: NodeId) -> Option<NodeId> {
        self.parent(id).filter(|&p| self.element(p).is_some())
    }

    /// `id` and what is under it, in document order.
    pub fn subtree(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = alloc::vec![id];
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n].children.iter().rev());
        }
        out
    }

    /// All the text under `id`, as written.
    pub fn text_content(&self, id: NodeId) -> String {
        let mut s = String::new();
        for n in self.subtree(id) {
            if let Data::Text(t) = &self.nodes[n].data {
                s.push_str(t);
            }
        }
        s
    }

    /// The first element named `name` under `id`, in document order.
    pub fn find(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.subtree(id).into_iter().find(|&n| self.name(n) == name)
    }

    /// The nearest element named `name` at or above `id`.
    pub fn closest(&self, id: NodeId, name: &str) -> Option<NodeId> {
        let mut at = Some(id);
        while let Some(n) = at {
            if self.name(n) == name {
                return Some(n);
            }
            at = self.parent(n);
        }
        None
    }

    /// The element whose `id` attribute is `id`.
    pub fn by_id(&self, id: &str) -> Option<NodeId> {
        (0..self.nodes.len()).find(|&n| {
            self.nodes[n].parent.is_some() && self.element(n).and_then(Element::id) == Some(id)
        })
    }

    /// The tree as indented text, for tests: `<name attr="v">` and
    /// `"text"` lines.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        self.dump_node(ROOT, 0, &mut out);
        out
    }

    fn dump_node(&self, id: NodeId, depth: usize, out: &mut String) {
        match &self.nodes[id].data {
            Data::Document => {}
            Data::Element(e) => {
                for _ in 1..depth {
                    out.push_str("  ");
                }
                out.push('<');
                out.push_str(&e.name);
                for (k, v) in &e.attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    out.push_str(v);
                    out.push('"');
                }
                out.push_str(">\n");
            }
            Data::Text(t) => {
                for _ in 1..depth {
                    out.push_str("  ");
                }
                out.push('"');
                out.push_str(t);
                out.push_str("\"\n");
            }
        }
        for &c in &self.nodes[id].children {
            self.dump_node(c, depth + 1, out);
        }
    }
}
