// SPDX-License-Identifier: MPL-2.0

//! What a Frond's `render` returns: a tree of what things *are*, with no
//! pixels, colors or fonts in it. The desktop decides how each is drawn.
//!
//! **A closed set.** A node, a field or a word this build does not know is
//! refused with its name, rather than drawn as nothing.

use std::collections::HashSet;

use serde::Deserialize;

use crate::capabilities::Capability;
use crate::error::{Code, FrondError};

/// Every node that is not a row of a list.
pub const MAX_NODES: usize = 4096;
pub const MAX_DEPTH: usize = 32;
/// Rows in one list. They cost nothing until they are in view.
pub const MAX_ROWS: usize = 20_000;
pub const MAX_TEXT_BYTES: usize = 4096;

/// A closed set of words an author writes, and the words themselves.
macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Deserialize)]
        pub enum $name { $($(#[$vdoc])* #[serde(rename = $word)] $variant),+ }
        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $word),+ }
            }
        }
    };
}

words!(
    /// A step of Koru's spacing scale.
    Gap { None = "none", Small = "s", Medium = "m", Large = "l", ExtraLarge = "xl" }
);
words!(
    /// Where a stack puts its children across its own direction. `start` is
    /// the reading start: the right, in Arabic.
    AlignTo { Start = "start", Center = "center", End = "end", Stretch = "stretch" }
);
words!(Fill { Ground = "ground", Panel = "panel", Raised = "raised" });
words!(TextRole {
    Title = "title",
    Heading = "heading",
    Body = "body",
    Label = "label",
    Meta = "meta",
});
words!(TextInk {
    Primary = "primary",
    Secondary = "secondary",
    Hint = "hint",
    Accent = "accent",
    Notice = "notice",
});
words!(IconSize { Small = "s", Medium = "m", Large = "l" });
words!(IconName {
    Page = "page",
    Folder = "folder",
    FolderOpen = "folder_open",
    Task = "task",
    Search = "search",
    Calendar = "calendar",
    Clock = "clock",
    Star = "star",
    Tag = "tag",
    Plus = "plus",
    Check = "check",
    Close = "close",
    Info = "info",
    Warning = "warning",
});
words!(Tone { Neutral = "neutral", Accent = "accent", Attention = "attention" });
words!(ButtonKind { Primary = "primary", Secondary = "secondary", Ghost = "ghost" });
words!(
    /// A part of Koru placed whole inside a Frond.
    SlotName { DocumentEditor = "document_editor", TasksView = "tasks_view" }
);
words!(
    /// One of Koru's own queues of tasks.
    BucketName {
        Today = "today",
        Next = "next",
        Upcoming = "upcoming",
        Later = "later",
        Completed = "completed",
    }
);
words!(Density { Compact = "compact", Comfortable = "comfortable" });

/// What every box of children can say about itself.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stack {
    pub gap: Option<Gap>,
    pub pad: Option<Gap>,
    pub align: Option<AlignTo>,
    pub fill: Option<Fill>,
    /// Take a share of the room the parent has left over.
    #[serde(default)]
    pub grow: bool,
    /// A fixed extent in logical pixels.
    pub width: Option<f32>,
    pub height: Option<f32>,
    #[serde(default)]
    pub children: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Text {
    pub text: String,
    pub role: Option<TextRole>,
    pub ink: Option<TextInk>,
    #[serde(default)]
    pub wrap: bool,
    #[serde(default)]
    pub grow: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Icon {
    pub icon: IconName,
    pub size: Option<IconSize>,
    pub ink: Option<TextInk>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Badge {
    pub label: String,
    pub tone: Option<Tone>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Button {
    pub id: String,
    pub label: String,
    pub icon: Option<IconName>,
    pub kind: Option<ButtonKind>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VirtualList {
    pub id: String,
    /// What a screen reader calls the list.
    pub label: Option<String>,
    pub density: Option<Density>,
    pub empty_title: Option<String>,
    pub empty_body: Option<String>,
    #[serde(default)]
    pub items: Vec<VirtualRow>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VirtualRow {
    pub id: String,
    pub label: String,
    pub secondary: Option<String>,
    pub icon: Option<IconName>,
    #[serde(default)]
    pub depth: u16,
    /// The Frond's own mark for the item it is about: the open document. Not
    /// the keyboard's place in the list, which is the host's.
    #[serde(default)]
    pub selected: bool,
    pub badge: Option<String>,
    #[serde(default)]
    pub has_children: bool,
    #[serde(default)]
    pub expanded: bool,
}

/// A line to type in. **What is typed is Koru's to keep**: a Frond hears it as
/// `input` events and can only clear it, by giving `resetToken` another value.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Input {
    pub id: String,
    /// Shown while the field is empty, and its name for a screen reader.
    pub placeholder: Option<String>,
    pub reset_token: Option<ResetToken>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ResetToken {
    Count(i64),
    Word(String),
}

/// Two parts side by side. The first has `width`, or `ratio` of the room, or
/// half of it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Split {
    pub width: Option<f32>,
    pub ratio: Option<f32>,
    /// A line between the two.
    #[serde(default)]
    pub divider: bool,
    pub children: Vec<Node>,
}

/// A small panel that scrolls. Everything in it is built, so what is long is
/// a [`VirtualList`] instead.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scroll {
    pub id: String,
    pub label: Option<String>,
    pub gap: Option<Gap>,
    pub pad: Option<Gap>,
    #[serde(default)]
    pub children: Vec<Node>,
}

/// Where Koru draws the open documents' tabs. The tabs are Koru's own: a
/// Frond places them, and is told when one is chosen or closed.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TabStrip {
    pub id: String,
}

/// Where a part of Koru is drawn. A place, and nothing about what is in it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostSlot {
    pub id: String,
    pub slot: SlotName,
    /// `tasks_view` only: the queue it shows, or else the list. Neither is
    /// today's.
    pub bucket: Option<BucketName>,
    pub list_id: Option<String>,
}

impl HostSlot {
    pub const fn capability(&self) -> Capability {
        match self.slot {
            SlotName::DocumentEditor => Capability::HostDocumentEditor,
            SlotName::TasksView => Capability::HostTasksView,
        }
    }

    fn check(&self) -> Result<(), FrondError> {
        let refuse = |detail: &str| Err(FrondError::new(Code::InvalidSlotProps, detail));
        match (self.slot, &self.bucket, &self.list_id) {
            (SlotName::DocumentEditor, None, None) => Ok(()),
            (SlotName::DocumentEditor, ..) => refuse("a document_editor has no bucket or listId"),
            (SlotName::TasksView, Some(_), Some(_)) => {
                refuse("a tasks_view has a bucket or a listId, not both")
            }
            (SlotName::TasksView, _, list) => text("listId", list.as_deref().unwrap_or_default()),
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Empty {}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum Node {
    Column(Stack),
    Row(Stack),
    Box(Stack),
    Spacer(Empty),
    Divider(Empty),
    Text(Text),
    Icon(Icon),
    Badge(Badge),
    Button(Button),
    Input(Input),
    VirtualList(VirtualList),
    Split(Split),
    Scroll(Scroll),
    TabStrip(TabStrip),
    HostSlot(HostSlot),
}

impl Node {
    pub fn children(&self) -> &[Self] {
        match self {
            Self::Column(stack) | Self::Row(stack) | Self::Box(stack) => &stack.children,
            Self::Split(split) => &split.children,
            Self::Scroll(scroll) => &scroll.children,
            Self::Spacer(_)
            | Self::Divider(_)
            | Self::Text(_)
            | Self::Icon(_)
            | Self::Badge(_)
            | Self::Button(_)
            | Self::Input(_)
            | Self::VirtualList(_)
            | Self::TabStrip(_)
            | Self::HostSlot(_) => &[],
        }
    }
}

/// What `render` returns, whole.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrondTree {
    /// What the Frond puts in the window's caption, between its left edge and
    /// Koru's own controls. Without it the Frond's name is there.
    pub caption: Option<Node>,
    pub root: Node,
}

/// How much was in a tree: what the budgets are about, and what the diagnosis
/// variable prints.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeCounts {
    pub nodes: usize,
    pub rows: usize,
}

fn invalid(detail: impl Into<String>) -> FrondError {
    FrondError::new(Code::TreeInvalid, detail)
}

fn too_large(detail: impl Into<String>) -> FrondError {
    FrondError::new(Code::TreeTooLarge, detail)
}

impl FrondTree {
    /// Every node, in reading order.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        let mut left = vec![&self.root];
        left.extend(&self.caption);
        std::iter::from_fn(move || {
            let node = left.pop()?;
            left.extend(node.children().iter().rev());
            Some(node)
        })
    }

    pub fn slots(&self) -> impl Iterator<Item = &HostSlot> {
        self.nodes().filter_map(|node| match node {
            Node::HostSlot(slot) => Some(slot),
            _ => None,
        })
    }

    /// Where the tabs go, if this tree shows them.
    pub fn tab_strip(&self) -> Option<&TabStrip> {
        self.nodes().find_map(|node| match node {
            Node::TabStrip(strip) => Some(strip),
            _ => None,
        })
    }

    /// Read and judge what `render` returned.
    pub fn parse(json: &str) -> Result<(Self, TreeCounts), FrondError> {
        let tree: Self = serde_json::from_str(json).map_err(|error| {
            // Past serde's own nesting limit, which is above ours.
            if error.to_string().contains("recursion limit") {
                too_large(format!("the tree is deeper than {MAX_DEPTH}"))
            } else {
                invalid(error.to_string())
            }
        })?;
        let counts = tree.check()?;
        Ok((tree, counts))
    }

    fn check(&self) -> Result<TreeCounts, FrondError> {
        let mut check = Check::default();
        if let Some(caption) = &self.caption {
            check.no_room = Some("the caption");
            check.node(caption, 1)?;
            check.no_room = None;
        }
        check.node(&self.root, 1)?;
        Ok(check.counts)
    }
}

#[derive(Default)]
struct Check<'a> {
    counts: TreeCounts,
    ids: HashSet<&'a str>,
    tabs: bool,
    slots: HashSet<SlotName>,
    /// Inside what has no height to give, and its name.
    no_room: Option<&'static str>,
}

impl<'a> Check<'a> {
    fn id(&mut self, id: &'a str) -> Result<(), FrondError> {
        text("id", id)?;
        if id.is_empty() {
            return Err(invalid("an id is empty"));
        }
        if !self.ids.insert(id) {
            return Err(invalid(format!("the id \"{id}\" is used twice")));
        }
        Ok(())
    }

    fn node(&mut self, node: &'a Node, depth: usize) -> Result<(), FrondError> {
        self.counts.nodes += 1;
        if self.counts.nodes > MAX_NODES {
            return Err(too_large(format!("more than {MAX_NODES} nodes")));
        }
        if depth > MAX_DEPTH {
            return Err(too_large(format!("the tree is deeper than {MAX_DEPTH}")));
        }
        match node {
            Node::Column(stack) | Node::Row(stack) | Node::Box(stack) => {
                for (name, extent) in [("width", stack.width), ("height", stack.height)] {
                    if extent.is_some_and(|v| !(0.0..=10_000.0).contains(&v)) {
                        return Err(invalid(format!("{name}: 0 to 10000")));
                    }
                }
                for child in &stack.children {
                    self.node(child, depth + 1)?;
                }
            }
            Node::Spacer(_) | Node::Divider(_) | Node::Icon(_) => {}
            Node::Text(node) => text("text", &node.text)?,
            Node::Badge(badge) => text("label", &badge.label)?,
            Node::Button(button) => {
                self.id(&button.id)?;
                text("label", &button.label)?;
            }
            Node::Input(input) => {
                self.id(&input.id)?;
                text(
                    "placeholder",
                    input.placeholder.as_deref().unwrap_or_default(),
                )?;
                if let Some(ResetToken::Word(word)) = &input.reset_token {
                    text("resetToken", word)?;
                }
            }
            Node::VirtualList(list) => {
                self.fills("VirtualList")?;
                self.list(list)?;
            }
            Node::Split(split) => {
                let sized = |v: Option<f32>, most: f32| v.is_none_or(|v| (0.0..=most).contains(&v));
                if split.children.len() != 2 {
                    return Err(invalid("a Split has two children"));
                }
                if split.width.is_some() && split.ratio.is_some() {
                    return Err(invalid("a Split has a width or a ratio, not both"));
                }
                if !sized(split.width, 10_000.0) || !sized(split.ratio, 1.0) {
                    return Err(invalid("a Split's width is 0 to 10000, its ratio 0 to 1"));
                }
                for child in &split.children {
                    self.node(child, depth + 1)?;
                }
            }
            Node::Scroll(scroll) => {
                self.fills("Scroll")?;
                self.id(&scroll.id)?;
                text("label", scroll.label.as_deref().unwrap_or_default())?;
                self.no_room = Some("a Scroll");
                for child in &scroll.children {
                    self.node(child, depth + 1)?;
                }
                self.no_room = None;
            }
            Node::TabStrip(strip) => {
                self.id(&strip.id)?;
                if std::mem::replace(&mut self.tabs, true) {
                    return Err(invalid("more than one TabStrip"));
                }
            }
            Node::HostSlot(slot) => {
                self.fills("HostSlot")?;
                self.id(&slot.id)?;
                slot.check()?;
                if !self.slots.insert(slot.slot) {
                    return Err(invalid(format!(
                        "more than one HostSlot \"{}\"",
                        slot.slot.as_str()
                    )));
                }
            }
        }
        Ok(())
    }

    /// What takes the room it is given has none to take inside a [`Scroll`] or
    /// in the caption.
    fn fills(&self, name: &str) -> Result<(), FrondError> {
        match self.no_room {
            Some(place) => Err(invalid(format!("a {name} cannot be inside {place}"))),
            None => Ok(()),
        }
    }

    fn list(&mut self, list: &'a VirtualList) -> Result<(), FrondError> {
        self.id(&list.id)?;
        for said in [&list.label, &list.empty_title, &list.empty_body]
            .into_iter()
            .flatten()
        {
            text("list text", said)?;
        }
        if list.items.len() > MAX_ROWS {
            return Err(too_large(format!("more than {MAX_ROWS} rows in a list")));
        }
        self.counts.rows += list.items.len();
        // A row's id is its own list's: two lists may show one document.
        let mut rows = HashSet::with_capacity(list.items.len());
        for row in &list.items {
            text("id", &row.id)?;
            text("label", &row.label)?;
            for said in [&row.secondary, &row.badge].into_iter().flatten() {
                text("row text", said)?;
            }
            if row.id.is_empty() || !rows.insert(row.id.as_str()) {
                return Err(invalid(format!(
                    "the row id \"{}\" is empty or used twice",
                    row.id
                )));
            }
        }
        Ok(())
    }
}

fn text(field: &str, said: &str) -> Result<(), FrondError> {
    if said.len() > MAX_TEXT_BYTES {
        return Err(too_large(format!(
            "{field}: more than {MAX_TEXT_BYTES} bytes"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(root: &str) -> Code {
        FrondTree::parse(&format!("{{\"root\":{root}}}"))
            .unwrap_err()
            .code
    }

    #[test]
    fn a_tree_is_read_and_counted() {
        let (tree, counts) = FrondTree::parse(
            r#"{"root":{"type":"Column","gap":"s","children":[
                {"type":"Text","text":"Pages","role":"heading"},
                {"type":"VirtualList","id":"docs","items":[
                    {"id":"a","label":"A","hasChildren":true},{"id":"b","label":"B","depth":1}]}]}}"#,
        )
        .unwrap();
        assert_eq!(counts, TreeCounts { nodes: 3, rows: 2 });
        let Node::Column(root) = tree.root else {
            panic!("a column")
        };
        assert!(matches!(&root.children[1], Node::VirtualList(list) if list.items[0].has_children));
    }

    #[test]
    fn a_word_we_do_not_know_is_refused_by_name() {
        for root in [
            r#"{"type":"WebView"}"#,
            r#"{"type":"Text","text":"a","color":"red"}"#,
            r#"{"type":"Text","text":"a","ink":"red"}"#,
            r#"{"type":"Divider","id":"x"}"#,
            r#"{"type":"Button","label":"no id"}"#,
            "null",
        ] {
            assert_eq!(code(root), Code::TreeInvalid, "{root}");
        }
        let error = FrondTree::parse(r#"{"root":{"type":"WebView"}}"#).unwrap_err();
        assert!(error.detail.contains("WebView"));
    }

    #[test]
    fn ids_are_present_and_used_once() {
        let twice = r#"{"type":"Row","children":[{"type":"Button","id":"a","label":"1"},{"type":"Button","id":"a","label":"2"}]}"#;
        assert_eq!(code(twice), Code::TreeInvalid);
        let rows = r#"{"type":"VirtualList","id":"l","items":[{"id":"a","label":""},{"id":"a","label":""}]}"#;
        assert_eq!(code(rows), Code::TreeInvalid);
    }

    #[test]
    fn a_slot_and_a_strip_are_places_there_is_one_of() {
        let both = r#"{"type":"Split","ratio":0.3,"children":[
            {"type":"Scroll","id":"s","children":[{"type":"Text","text":"a"}]},
            {"type":"Column","children":[{"type":"TabStrip","id":"t"},
                {"type":"HostSlot","id":"e","slot":"document_editor"}]}]}"#;
        let (tree, counts) = FrondTree::parse(&format!("{{\"root\":{both}}}")).unwrap();
        assert_eq!(counts.nodes, 6);
        assert_eq!(tree.tab_strip().unwrap().id, "t");
        assert_eq!(tree.slots().next().unwrap().id, "e");

        let row = |children: &str| format!(r#"{{"type":"Row","children":[{children}]}}"#);
        for refused in [
            row(r#"{"type":"TabStrip","id":"a"},{"type":"TabStrip","id":"b"}"#),
            row(r#"{"type":"HostSlot","id":"a","slot":"document_editor"},{"type":"HostSlot","id":"b","slot":"document_editor"}"#),
            r#"{"type":"HostSlot","id":"a","slot":"document_editor","documentId":"x"}"#.into(),
            r#"{"type":"HostSlot","id":"a","slot":"terminal"}"#.into(),
            r#"{"type":"Scroll","id":"a","children":[{"type":"VirtualList","id":"l"}]}"#.into(),
            r#"{"type":"Split","children":[{"type":"Spacer"}]}"#.into(),
            r#"{"type":"Split","ratio":0.5,"width":9,"children":[{"type":"Spacer"},{"type":"Spacer"}]}"#.into(),
            r#"{"type":"Split","ratio":2,"children":[{"type":"Spacer"},{"type":"Spacer"}]}"#.into(),
        ] {
            assert_eq!(code(&refused), Code::TreeInvalid, "{refused}");
        }
    }

    #[test]
    fn a_tasks_view_shows_a_queue_or_a_list_and_an_editor_neither() {
        let slot = |rest: &str| format!(r#"{{"type":"HostSlot","id":"t","slot":{rest}}}"#);
        for allowed in [
            r#""tasks_view""#,
            r#""tasks_view","bucket":"upcoming""#,
            r#""tasks_view","listId":"x""#,
        ] {
            assert!(FrondTree::parse(&format!("{{\"root\":{}}}", slot(allowed))).is_ok());
        }
        for refused in [
            r#""tasks_view","bucket":"today","listId":"x""#,
            r#""document_editor","bucket":"today""#,
            r#""document_editor","listId":"x""#,
        ] {
            assert_eq!(code(&slot(refused)), Code::InvalidSlotProps, "{refused}");
        }
        assert_eq!(
            code(&slot(r#""tasks_view","bucket":"soon""#)),
            Code::TreeInvalid
        );
    }

    #[test]
    fn the_caption_holds_tabs_and_controls_and_nothing_that_needs_height() {
        let tree = |caption: &str| {
            FrondTree::parse(&format!(
                r#"{{"caption":{caption},"root":{{"type":"Input","id":"find","resetToken":1}}}}"#
            ))
        };
        let (tabs, counts) = tree(r#"{"type":"TabStrip","id":"tabs"}"#).unwrap();
        assert_eq!(counts.nodes, 2);
        assert_eq!(tabs.tab_strip().unwrap().id, "tabs");
        for refused in [
            r#"{"type":"VirtualList","id":"l"}"#,
            r#"{"type":"HostSlot","id":"e","slot":"document_editor"}"#,
            r#"{"type":"Button","id":"find","label":"the root has this id"}"#,
        ] {
            assert_eq!(tree(refused).unwrap_err().code, Code::TreeInvalid);
        }
    }

    #[test]
    fn every_bound_holds() {
        let row = |n: usize| format!(r#"{{"id":"{n}","label":""}}"#);
        let list = |len: usize| {
            let rows: Vec<String> = (0..len).map(row).collect();
            format!(
                r#"{{"type":"VirtualList","id":"l","items":[{}]}}"#,
                rows.join(",")
            )
        };
        assert!(FrondTree::parse(&format!("{{\"root\":{}}}", list(MAX_ROWS))).is_ok());
        assert_eq!(code(&list(MAX_ROWS + 1)), Code::TreeTooLarge);

        let wide = |len: usize| {
            let all = vec![r#"{"type":"Spacer"}"#; len].join(",");
            format!(r#"{{"type":"Row","children":[{all}]}}"#)
        };
        assert!(FrondTree::parse(&format!("{{\"root\":{}}}", wide(MAX_NODES - 1))).is_ok());
        assert_eq!(code(&wide(MAX_NODES)), Code::TreeTooLarge);

        let deep = |len: usize| {
            (1..len).fold(r#"{"type":"Spacer"}"#.to_owned(), |inner, _| {
                format!(r#"{{"type":"Box","children":[{inner}]}}"#)
            })
        };
        assert!(FrondTree::parse(&format!("{{\"root\":{}}}", deep(MAX_DEPTH))).is_ok());
        assert_eq!(code(&deep(MAX_DEPTH + 1)), Code::TreeTooLarge);
        assert_eq!(code(&deep(400)), Code::TreeTooLarge);

        let long = "x".repeat(MAX_TEXT_BYTES + 1);
        assert_eq!(
            code(&format!(r#"{{"type":"Text","text":"{long}"}}"#)),
            Code::TreeTooLarge
        );
        assert_eq!(code(r#"{"type":"Box","width":-4}"#), Code::TreeInvalid);
    }
}
