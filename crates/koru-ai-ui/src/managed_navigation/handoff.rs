// SPDX-License-Identifier: MPL-2.0
//! **A conversation handed to another agent, as a card** (Steven,
//! 2026-12-01: "Show the icons for the models before the model mention …
//! Show the document as an artifact the user can click"). Under *Handed
//! over*, each agent's mark before its name, an arrow between them; under
//! them the handoff file as a tile — the old agent's note and the
//! conversation so far — which a press opens.

use koru_ai_core::AiProviderId;
use koru_draw::el::{ElState, FrameCx, Leaf};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{icons, scene, theme, theme::role};
use vello::Scene;
use vello::kurbo::Affine;

use super::Row;

const RADIUS: f32 = 12.0;
const PAD: f32 = 12.0;
const META_H: f32 = 18.0;
const LINE_H: f32 = 24.0;
const GAP: f32 = 6.0;
const MARK: f32 = 16.0;
const MARK_GAP: f32 = 6.0;
const ARROW: f32 = 14.0;
const ARROW_GAP: f32 = 10.0;
const FILE_GAP: f32 = 10.0;
const FILE_H: f32 = 44.0;
const FILE_RADIUS: f32 = 8.0;
const FILE_ICON: f32 = 18.0;

/// One handoff, as its row holds it.
#[derive(Clone)]
pub(crate) struct Card {
    /// *Handed over*, in the person's language.
    pub heading: String,
    pub from: String,
    pub to: String,
    pub from_provider: Option<AiProviderId>,
    pub to_provider: Option<AiProviderId>,
    /// The file: its name, what it holds, and where it is.
    pub file: Option<File>,
    /// The new agent's name goes under the old one's: the line is too
    /// narrow for both.
    pub wrap: bool,
}

#[derive(Clone)]
pub(crate) struct File {
    pub name: String,
    /// *Handoff note and conversation*, or *The conversation so far*.
    pub holds: String,
    pub path: String,
}

/// An agent's provider from the kind the engine recorded (`codex`,
/// `claude-acp`), as the picker names it.
pub(crate) fn provider(kind: Option<&str>) -> Option<AiProviderId> {
    AiProviderId::parse(format!("agent-{}", kind?)).ok()
}

/// The card from an `agent_switched` notice; `None` for any other.
pub(crate) fn card(reference: &serde_json::Value, lang: koru_i18n::Lang) -> Option<Card> {
    use koru_i18n::{Key as Words, t};
    if reference.get("notice")?.as_str()? != "agent_switched" {
        return None;
    }
    let text = |field: &str| {
        reference
            .get(field)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned()
    };
    let file = reference
        .get("path")
        .and_then(|v| v.as_str())
        .filter(|path| !path.trim().is_empty())
        .map(|path| File {
            name: path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned(),
            holds: t(
                lang,
                if reference["note"] == true {
                    Words::BotsHandoffFileNote
                } else {
                    Words::BotsHandoffFileConversation
                },
            )
            .to_owned(),
            path: path.to_owned(),
        });
    Some(Card {
        heading: t(lang, Words::BotsHandoffHeading).to_owned(),
        from: text("from"),
        to: text("to"),
        from_provider: provider(reference.get("from_provider").and_then(|v| v.as_str())),
        to_provider: provider(reference.get("to_provider").and_then(|v| v.as_str())),
        file,
        wrap: false,
    })
}

/// An agent's place on the line: its mark, when it has one, and its name.
fn agent_width(engine: &mut TextEngine, name: &str, mark: bool) -> f32 {
    let words = engine.simple_layout(name, role::content_row()).width();
    words + if mark { MARK + MARK_GAP } else { 0.0 }
}

/// Whether the two agents are two lines at `width`.
pub(crate) fn wraps(engine: &mut TextEngine, card: &Card, width: f32) -> bool {
    let line = agent_width(engine, &card.from, card.from_provider.is_some())
        + ARROW_GAP * 2.0
        + ARROW
        + agent_width(engine, &card.to, card.to_provider.is_some());
    line > width - PAD * 2.0
}

/// The card's height: its heading, one or two lines of agents, and the
/// file's tile when there is one.
pub(crate) fn height(card: &Card) -> f32 {
    PAD + META_H
        + GAP
        + LINE_H * if card.wrap { 2.0 } else { 1.0 }
        + if card.file.is_some() {
            FILE_GAP + FILE_H
        } else {
            0.0
        }
        + PAD
}

/// The card as an element: a button that opens the file when there is one.
pub(super) fn tree(row: &Row, card: &Card) -> koru_draw::el::El {
    use koru_draw::el::{Action, Key, Role, col, leaf};
    let el = col("Bot handoff card")
        .id(Key::model(row.id.as_u128(), "bot-thread"))
        .radius(theme::Radius::Px(RADIUS))
        .states(&super::THREAD_STATES)
        .child(
            leaf(
                "Handoff",
                Painter {
                    card: card.clone(),
                    height: height(card),
                },
            )
            .decorative(),
        );
    let name = format!("{}: {} → {}", card.heading, card.from, card.to);
    match &card.file {
        Some(file) => el
            .hit()
            .focusable()
            .action(Action::Click)
            .semantics(Role::Button)
            .name_text(format!("{name}. {}, {}", file.holds, file.name)),
        None => el.semantics(Role::Group).name_text(name),
    }
}

struct Painter {
    card: Card,
    height: f32,
}

impl Painter {
    /// An agent at `x` on the line at `y`: its mark, then its name cut to
    /// `room`. Returns where it ends.
    #[allow(clippy::too_many_arguments)]
    fn agent(
        canvas: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        provider: Option<&AiProviderId>,
        name: &str,
        x: f32,
        y: f32,
        room: f32,
    ) -> f32 {
        let p = theme::p();
        let mut x = x;
        if let Some(provider) = provider {
            crate::model_picker::draw_provider_mark(
                canvas,
                root,
                engine,
                provider,
                true,
                Rect::new(x, y + (LINE_H - MARK) * 0.5, MARK, MARK),
                p.text,
            );
            x += MARK + MARK_GAP;
        }
        let mark = if provider.is_some() {
            MARK + MARK_GAP
        } else {
            0.0
        };
        let words = engine.elided(name, role::content_row(), (room - mark).max(1.0));
        let words = engine.simple_layout(&words, role::content_row());
        let (_, wy) = scene::centre_in(&words, Rect::new(x, y, 1.0, LINE_H));
        scene::draw_layout(canvas, root, &words, x, wy, Some(p.text));
        x + words.width()
    }
}

impl Leaf for Painter {
    fn measure(&self, width: Option<f32>) -> (f32, f32) {
        (width.unwrap_or(1.0), self.height)
    }

    fn paint(
        &self,
        canvas: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _cx: &FrameCx,
        state: ElState,
    ) {
        let p = theme::p();
        let card = &self.card;
        let shape = scene::rrect(at.x, at.y, at.w, at.h, RADIUS);
        scene::fill(canvas, root, p.bg, &shape);
        scene::stroke(canvas, root, p.panel_border, theme::BORDER_W, &shape);
        let inner = (at.w - PAD * 2.0).max(1.0);
        let x = at.x + PAD;
        let mut y = at.y + PAD;
        // *Handed over*.
        let heading = engine.simple_layout(&card.heading, role::meta());
        let (_, hy) = scene::centre_in(&heading, Rect::new(x, y, 1.0, META_H));
        scene::draw_layout(canvas, root, &heading, x, hy, Some(p.text_dim));
        y += META_H + GAP;
        // The agents: mark and name, an arrow, mark and name.
        // On one line each name keeps its room; one too long for half
        // gives way to the other.
        let from_room = if card.wrap {
            inner
        } else {
            let room = (inner - ARROW - ARROW_GAP * 2.0).max(1.0);
            let from = agent_width(engine, &card.from, card.from_provider.is_some());
            let to = agent_width(engine, &card.to, card.to_provider.is_some());
            from.min(room - to.min(room * 0.5))
        };
        let end = Self::agent(
            canvas,
            root,
            engine,
            card.from_provider.as_ref(),
            &card.from,
            x,
            y,
            from_room,
        );
        let (arrow_x, to_y) = if card.wrap {
            (x, y + LINE_H)
        } else {
            (end + ARROW_GAP, y)
        };
        let arrow = engine.icon_layout(icons::ARROW_RIGHT, ARROW);
        let (_, ay) = scene::centre_in(&arrow, Rect::new(arrow_x, to_y, ARROW, LINE_H));
        scene::draw_layout(canvas, root, &arrow, arrow_x, ay, Some(p.text_dim));
        let to_x = arrow_x + ARROW + ARROW_GAP;
        Self::agent(
            canvas,
            root,
            engine,
            card.to_provider.as_ref(),
            &card.to,
            to_x,
            to_y,
            (at.x + at.w - PAD - to_x).max(1.0),
        );
        y = to_y + LINE_H;
        // The file, as a tile a press opens.
        let Some(file) = &card.file else {
            return;
        };
        y += FILE_GAP;
        let tile = scene::rrect(x, y, inner, FILE_H, FILE_RADIUS);
        scene::fill(canvas, root, p.code_bg, &tile);
        if state.hovered {
            scene::fill(canvas, root, p.hover_tint, &tile);
        }
        scene::stroke(
            canvas,
            root,
            if state.hovered {
                p.control_border
            } else {
                p.panel_border
            },
            theme::BORDER_W,
            &tile,
        );
        let glyph = engine.icon_layout(icons::FILE, FILE_ICON);
        let gx = x + 12.0;
        let (_, gy) = scene::centre_in(&glyph, Rect::new(gx, y, FILE_ICON, FILE_H));
        scene::draw_layout(canvas, root, &glyph, gx, gy, Some(p.text_dim));
        let words_x = gx + FILE_ICON + 10.0;
        let room = (x + inner - 12.0 - words_x).max(1.0);
        let name = engine.elided(&file.name, role::content_row(), room);
        let name = engine.simple_layout(&name, role::content_row());
        let holds = engine.elided(&file.holds, role::meta(), room);
        let holds = engine.simple_layout(&holds, role::meta());
        let top = y + (FILE_H - name.height() - holds.height()) * 0.5;
        scene::draw_layout(canvas, root, &name, words_x, top, Some(p.text));
        scene::draw_layout(
            canvas,
            root,
            &holds,
            words_x,
            top + name.height(),
            Some(p.text_dim),
        );
    }
}
