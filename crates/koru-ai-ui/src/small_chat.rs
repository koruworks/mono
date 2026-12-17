// SPDX-License-Identifier: MPL-2.0
//! One retained small chat for a desktop bubble or a page. A host lends
//! its live chat or the existing queue view to the measured body. Neither
//! the session nor the composer is reconstructed when a card opens.
use koru_draw::{
    el::{Action, El, Frame, FrameCx, Key, Role, TextCache, col, divider, row, text},
    face::Face,
    geometry::Rect,
    icons,
    text::TextEngine,
    theme::{Ink, Line, Metric, Radius, Space, Surface, roles},
};
use koru_i18n::{Key as Word, Lang, t};
use koru_ui::icon_button::{self, Metrics, State, Tone};
use uuid::Uuid;
use vello::{Scene, kurbo::Affine};
use winit::keyboard::{Key as Input, NamedKey};

#[cfg(test)]
mod tests;

const HEIGHT: Metric = Metric::new("SMALL_CHAT_HEADER_MIN", 56.);
const AVATAR: Metric = Metric::new("SMALL_CHAT_AVATAR", 36.);
const BUTTON: Metric = Metric::new("SMALL_CHAT_BUTTON", 32.);
const BODY: Key = Key::surface("small-chat", "body");
const FACE: Key = Key::surface("small-chat", "face");

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Host {
    Desktop {
        can_float: bool,
    },
    /// The optional output opens the thread's work. Never offer the
    /// desktop float action for a page-bound conversation.
    Page {
        output: Option<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Header {
    pub host: Host,
    pub title: String,
    pub bot: String,
    pub avatar: u8,
    pub status: String,
    pub ink: Ink,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Back,
    Open,
    Float,
    Close,
    Output,
}

impl Control {
    pub fn part(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Open => "open",
            Self::Float => "float",
            Self::Close => "close",
            Self::Output => "output",
        }
    }
    fn glyph(self, rtl: bool) -> char {
        match self {
            Self::Back if rtl => icons::CARET_RIGHT,
            Self::Back => icons::CARET_LEFT,
            Self::Open => icons::POP_OUT,
            Self::Float => icons::WINDOW_RESTORE,
            Self::Close => icons::WINDOW_CLOSE,
            Self::Output => icons::LINK,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Button {
    pub control: Control,
    pub key: Key,
    pub rect: Rect,
    pub name: String,
}

/// The header and the body share one layout, including when embedded at
/// a nonzero origin. All controls belong to a single opening.
pub struct KoruSmallChat {
    header: Header,
    opening: Uuid,
    card: bool,
    cache: TextCache,
    frame: Option<(El, Frame)>,
    buttons: Vec<Button>,
    focus: Option<Control>,
    hover: Option<Control>,
    request: Option<Control>,
}

impl KoruSmallChat {
    pub fn new(header: Header) -> Self {
        Self {
            header,
            opening: Uuid::new_v4(),
            card: false,
            cache: Default::default(),
            frame: None,
            buttons: vec![],
            focus: None,
            hover: None,
            request: None,
        }
    }

    pub fn showing_card(&self) -> bool {
        self.card
    }
    pub fn on_page(&self) -> bool {
        matches!(self.header.host, Host::Page { .. })
    }
    pub fn title(&self) -> &str {
        &self.header.title
    }
    /// Truncation only affects paint. Announce both lines in full.
    pub fn identity(&self) -> Option<(Key, String, Rect)> {
        let key = Key::model(self.opening.as_u128(), "identity");
        let node = self.frame.as_ref()?.1.node(key)?;
        let Some(koru_draw::el::Name::Text(label)) = &node.label else {
            return None;
        };
        (node.rect.w > 0. && node.rect.h > 0.).then(|| (key, label.clone(), node.rect))
    }
    pub fn controls(&self) -> &[Button] {
        &self.buttons
    }
    pub fn focused(&self) -> Option<Control> {
        self.focus
    }
    pub fn take_request(&mut self) -> Option<Control> {
        self.request.take()
    }
    pub fn invalidate(&mut self) {
        self.frame = None;
        self.buttons.clear();
        self.hover = None;
        self.cache.clear();
    }
    /// Call on every navigation, including replacing a card for the
    /// same Bot. A delayed action on a retired opening must do nothing.
    pub fn enter(&mut self, card: bool) {
        self.card = card;
        self.opening = Uuid::new_v4();
        self.focus = None;
        self.request = None;
        self.invalidate();
    }
    pub fn update(&mut self, header: Header) {
        if self.header == header {
            return;
        }
        if self.header.host != header.host {
            self.enter(self.card);
        } else {
            self.invalidate();
        }
        self.header = header;
    }

    /// Layout is independent of input, accessibility and paint.
    pub fn layout(&mut self, engine: &mut TextEngine, at: Rect, lang: Lang) {
        let h = &self.header;
        let rtl = lang.is_rtl();
        let mut actions = vec![];
        let mut button = |control: Control, word: Word| {
            let name = t(lang, word);
            let key = Key::model(self.opening.as_u128(), control.part());
            actions.push((control, key, name.to_owned()));
            row("Chat header button")
                .id(key)
                .w(BUTTON)
                .h(BUTTON)
                .hit()
                .focusable()
                .action(Action::Focus)
                .action(Action::Click)
                .semantics(Role::Button)
                .name_text(name)
        };
        let mut parts = vec![
            button(Control::Back, Word::Back),
            row("Bot face").id(FACE).w(AVATAR).h(AVATAR),
            col("Chat identity")
                .id(Key::model(self.opening.as_u128(), "identity"))
                .fill()
                .clip()
                .semantics(Role::Heading)
                .name_text(format!("{} · {}", h.title, h.status))
                .child(text(&h.title).role(roles::UI).truncate())
                .child(text(&h.status).role(roles::META).ink(h.ink).truncate()),
            button(
                Control::Open,
                match h.host {
                    Host::Desktop { .. } => Word::SmallChatOpen,
                    Host::Page { .. } => Word::AssignOpenTab,
                },
            ),
        ];
        if matches!(h.host, Host::Desktop { can_float: true }) {
            parts.push(button(Control::Float, Word::SmallChatFloat));
        }
        parts.push(button(Control::Close, Word::ViewerClose));
        if rtl {
            parts.reverse();
        }
        let mut tree = col("KoruSmallChat")
            .id(Key::model(self.opening.as_u128(), "container"))
            .clip()
            .bg(Surface::Raised)
            .semantics(Role::Group)
            .name_text(&h.title)
            .child(
                row("Compact header")
                    .pad_x(Space::S2)
                    .gap(Space::S1)
                    .min_h(HEIGHT)
                    .items_center()
                    .children(parts),
            )
            .child(divider(Line::Divider));
        if !self.card
            && let Host::Page {
                output: Some(label),
            } = &h.host
            && !label.trim().is_empty()
        {
            let key = Key::model(self.opening.as_u128(), Control::Output.part());
            actions.push((Control::Output, key, label.clone()));
            let bg = if self.focus == Some(Control::Output) {
                Surface::Selected
            } else if self.hover == Some(Control::Output) {
                Surface::Hover
            } else {
                Surface::Chip
            };
            tree = tree
                .child(
                    row("Made in this thread").pad(Space::S2).child(
                        row("Thread output")
                            .id(key)
                            .fill()
                            .pad_x(Space::S2)
                            .min_h(BUTTON)
                            .radius(Radius::M)
                            .bg(bg)
                            .items_center()
                            .hit()
                            .focusable()
                            .action(Action::Click)
                            .action(Action::Focus)
                            .semantics(Role::Button)
                            .name_text(label)
                            .child(text(label).role(roles::META).truncate().fill()),
                    ),
                )
                .child(divider(Line::Divider));
        }
        let content = if self.card {
            "Attached card"
        } else {
            "Conversation and composer"
        };
        tree = tree.child(col(content).id(BODY).fill().clip());
        let frame = tree.layout(engine, &mut self.cache, at, FrameCx::root());
        self.buttons = actions
            .into_iter()
            .filter_map(|(control, key, name)| {
                let rect = frame.node(key)?.rect;
                (rect.w > 0.
                    && rect.h > 0.
                    && rect.x >= at.x
                    && rect.y >= at.y
                    && rect.x + rect.w <= at.x + at.w + 0.01
                    && rect.y + rect.h <= at.y + at.h + 0.01)
                    .then_some(Button {
                        control,
                        key,
                        rect,
                        name,
                    })
            })
            .collect();
        if self
            .focus
            .is_some_and(|a| !self.buttons.iter().any(|b| b.control == a))
        {
            self.focus = None;
        }
        self.frame = Some((tree, frame));
    }

    pub fn body(&self) -> Option<Rect> {
        Some(self.frame.as_ref()?.1.node(BODY)?.rect)
    }
    pub fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        lang: Lang,
        mut body: impl FnMut(&mut Scene, Affine, Rect),
    ) {
        let Some((tree, frame)) = &self.frame else {
            return;
        };
        frame.paint_with_host(tree, scene, root, engine, |node, scene, root, engine| {
            let Some(key) = node.key else { return };
            let r = node.rect;
            if key == BODY {
                // The callback paints a separate retained surface. Its
                // popovers and transcript may not cover the host header.
                let bounds = koru_draw::scene::rect(r.x, r.y, r.w, r.h);
                scene.push_clip_layer(vello::peniko::Fill::NonZero, root, &bounds);
                let _clip = koru_draw::inspect::clip(root, bounds);
                body(scene, root, r);
                scene.pop_layer();
            } else if key == FACE {
                Face::new(self.header.avatar, &self.header.bot).draw_in(
                    scene,
                    root,
                    engine,
                    r,
                    FrameCx::root().palette(),
                );
            } else if let Some(b) = self.buttons.iter().find(|b| b.key == key)
                && b.control != Control::Output
            {
                icon_button::draw_focused(
                    scene,
                    root,
                    engine,
                    r,
                    b.control.glyph(lang.is_rtl()),
                    State {
                        hovered: self.hover == Some(b.control),
                        active: false,
                        disabled: false,
                    },
                    Metrics::INLINE,
                    Tone::Default,
                    self.focus == Some(b.control),
                );
            }
        });
    }
    pub fn hit(&self, x: f32, y: f32) -> Option<&Button> {
        self.buttons.iter().find(|b| b.rect.contains(x, y))
    }
    /// Message layout and the composer stay on the live surface.
    /// A card borrows their slot but never shares the composer's draft.
    pub fn draw(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        lang: Lang,
        live: &mut crate::ChatSurface,
        caret: bool,
        mut card: impl FnMut(&mut Scene, Affine, Rect),
    ) {
        self.paint(scene, root, engine, lang, |scene, root, r| {
            let origin = root * Affine::translate((r.x as f64, r.y as f64));
            let local = Rect::new(0., 0., r.w, r.h);
            if self.card {
                card(scene, origin, local);
            } else {
                live.set_viewport(local);
                live.draw_with_caret_phase(scene, origin, caret && self.focus.is_none());
            }
        });
    }
    pub fn hover(&mut self, x: f32, y: f32) -> bool {
        let new = self.hit(x, y).map(|b| b.control);
        if new == self.hover {
            return false;
        }
        self.hover = new;
        true
    }
    pub fn release_keyboard(&mut self) -> bool {
        self.focus.take().is_some()
    }
    pub fn activate(&mut self, key: Key, press: bool) -> bool {
        let Some(b) = self.buttons.iter().find(|b| b.key == key) else {
            return false;
        };
        self.focus = Some(b.control);
        if press {
            self.request = self.focus;
        }
        true
    }
    pub fn key(&mut self, key: &Input, reverse: bool, rtl: bool) -> bool {
        let n = self.buttons.len();
        if n == 0 {
            return false;
        }
        let Some(i) = self
            .buttons
            .iter()
            .position(|b| Some(b.control) == self.focus)
        else {
            if matches!(key, Input::Named(NamedKey::F6)) {
                self.focus = Some(self.buttons[if reverse { n - 1 } else { 0 }].control);
                return true;
            }
            return false;
        };
        match key {
            Input::Named(NamedKey::Escape | NamedKey::F6) => self.release_keyboard(),
            Input::Named(NamedKey::Enter | NamedKey::Space) => {
                self.activate(self.buttons[i].key, true)
            }
            Input::Named(NamedKey::Tab | NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                let back = if matches!(key, Input::Named(NamedKey::Tab)) {
                    reverse
                } else {
                    matches!(key, Input::Named(NamedKey::ArrowLeft)) != rtl
                };
                let next = if back { (i + n - 1) % n } else { (i + 1) % n };
                self.focus = Some(self.buttons[next].control);
                true
            }
            _ => false,
        }
    }
}

/// UI Lab's inert specimen exposes only paint. No activation or sending.
pub struct Specimen(Box<crate::ChatSurface>);

impl Specimen {
    pub fn new(lang: Lang) -> Self {
        use koru_ai_core::{
            AiProviderId, ChatRole, Message, MessageBlock, MessageBlockId, MessageBlockKind,
            MessageId, MessageState, ModelSelection, ReasoningChoice, Timestamp,
        };
        let mut surface = Box::new(crate::ChatSurface::new());
        let mut transcript = crate::unmade_transcript(ModelSelection {
            provider: AiProviderId::parse(AiProviderId::OPENAI).expect("known provider"),
            requested_model: String::new(),
            default_reasoning: ReasoningChoice::Default,
        });
        let markdown = t(lang, Word::SmallChatSample).to_owned();
        let id = MessageId::new();
        let at = Timestamp::from_millis(0);
        transcript.messages.push(Message {
            id,
            chat_id: transcript.chat.id,
            ordinal: 0,
            role: ChatRole::Assistant,
            state: MessageState::Complete,
            markdown: markdown.clone(),
            origin_message_id: None,
            provider: None,
            requested_model: None,
            resolved_model: None,
            error_class: None,
            created_at: at,
            completed_at: Some(at),
        });
        transcript.blocks.push(MessageBlock {
            id: MessageBlockId::new(),
            message_id: id,
            ordinal: 0,
            kind: MessageBlockKind::Paragraph,
            plain_text: markdown.clone(),
            markdown,
        });
        surface.transcript = Some(transcript);
        surface.validated_ready = true;
        surface.setup_open = false;
        surface.messages_dirty = true;
        Self(surface)
    }
    pub fn paint(&mut self, scene: &mut Scene, root: Affine, r: Rect) {
        self.0.set_viewport(Rect::new(0., 0., r.w, r.h));
        self.0.draw_with_caret_phase(
            scene,
            root * Affine::translate((r.x as f64, r.y as f64)),
            false,
        );
    }
}
