// SPDX-License-Identifier: MPL-2.0

//! The text fields a Frond places. **The words in one are the window's**, so
//! typing never waits for the script, and a Frond that is loaded again finds
//! them where they were.

use std::collections::{HashMap, HashSet};

use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::theme;
use koru_frond_runtime::FrondEvent;
use koru_frond_runtime::tree::{FrondTree, Input, Node, ResetToken};
use koru_ui::{InputStyle, TextInput};
use koru_workspace_host::{ImeTarget, ImeTargetId};
use vello::Scene;
use vello::kurbo::Affine;
use winit::keyboard::{Key, ModifiersState, NamedKey};

struct Field {
    input: TextInput,
    reset: Option<ResetToken>,
    /// Which field this is to the system's input method.
    control: u64,
}

pub(super) struct Inputs {
    fields: HashMap<String, Field>,
    owner: u64,
    next: u64,
    /// Being typed in by the input method, by its id.
    held: Option<String>,
}

pub(super) fn find<'a>(tree: &'a FrondTree, id: &str) -> Option<&'a Input> {
    inputs_of(tree).find(|input| input.id == id)
}

fn inputs_of(tree: &FrondTree) -> impl Iterator<Item = &Input> {
    tree.nodes().filter_map(|node| match node {
        Node::Input(input) => Some(input),
        _ => None,
    })
}

impl Inputs {
    pub fn new() -> Self {
        Self {
            fields: HashMap::new(),
            owner: uuid::Uuid::new_v4().as_u64_pair().0,
            next: 0,
            held: None,
        }
    }

    /// Follow a new tree. A field it still has keeps its words, unless the
    /// Frond gave it another reset token.
    pub fn follow(&mut self, engine: &mut TextEngine, tree: &FrondTree) {
        let ids: HashSet<&str> = inputs_of(tree).map(|input| input.id.as_str()).collect();
        self.fields.retain(|id, _| ids.contains(id.as_str()));
        for input in inputs_of(tree) {
            if let Some(field) = self.fields.get_mut(&input.id) {
                if field.reset != input.reset_token {
                    field.reset.clone_from(&input.reset_token);
                    field.input.set_text(engine, "");
                }
                continue;
            }
            self.next += 1;
            self.fields.insert(
                input.id.clone(),
                Field {
                    input: TextInput::new(engine, theme::role::row()),
                    reset: input.reset_token.clone(),
                    control: self.next,
                },
            );
        }
    }

    pub fn text(&self, id: &str) -> &str {
        self.fields
            .get(id)
            .map_or("", |field| field.input.raw_text())
    }

    /// Every field with words in it, as a script that has just started must
    /// hear them.
    pub fn standing(&self) -> Vec<FrondEvent> {
        let mut standing: Vec<_> = self
            .fields
            .iter()
            .filter(|(_, field)| !field.input.raw_text().is_empty())
            .collect();
        standing.sort_by_key(|(id, _)| *id);
        standing
            .into_iter()
            .map(|(id, field)| said(id, field))
            .collect()
    }

    /// Do `what` to a field. The event for it, if its words changed.
    fn change(&mut self, id: &str, what: impl FnOnce(&mut TextInput)) -> Option<FrondEvent> {
        let field = self.fields.get_mut(id)?;
        let before = field.input.raw_text().to_owned();
        what(&mut field.input);
        (field.input.raw_text() != before).then(|| said(id, field))
    }

    /// Put `text` in a field, as a screen reader may.
    pub fn set(&mut self, engine: &mut TextEngine, id: &str, text: &str) -> Option<FrondEvent> {
        self.change(id, |input| input.set_text(engine, text))
    }

    /// Type. `None` for a key the field has no use for.
    pub fn key(
        &mut self,
        engine: &mut TextEngine,
        id: &str,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> Option<Option<FrondEvent>> {
        let mut used = false;
        let clears = *key == Key::Named(NamedKey::Escape) && !self.text(id).is_empty();
        let event = self.change(id, |input| {
            if clears {
                input.set_text(engine, "");
                used = true;
            } else {
                used = input.key(engine, key, text, mods) == koru_ui::text_field::Typed::Handled;
            }
        });
        used.then_some(event)
    }

    pub fn click(&mut self, engine: &mut TextEngine, id: &str, r: Rect, x: f32, y: f32) {
        if let Some(field) = self.fields.get_mut(id) {
            field.input.click(engine, r, x, y);
            self.held = Some(id.to_owned());
        }
    }

    pub fn double_click(&mut self, engine: &mut TextEngine, id: &str, r: Rect, x: f32, y: f32) {
        if let Some(field) = self.fields.get_mut(id) {
            field.input.double_click(engine, r, x, y);
        }
    }

    /// The field a press is still selecting in.
    pub fn held(&self) -> Option<&str> {
        self.held.as_deref()
    }

    pub fn drag(&mut self, engine: &mut TextEngine, r: Rect, x: f32) -> bool {
        let Some(id) = &self.held else {
            return false;
        };
        self.fields
            .get_mut(id)
            .is_some_and(|field| field.input.drag(engine, r, x))
    }

    pub fn release(&mut self) -> bool {
        let Some(id) = self.held.take() else {
            return false;
        };
        if let Some(field) = self.fields.get_mut(&id) {
            field.input.release();
        }
        true
    }

    pub fn ime_target(&self, id: &str, r: Rect) -> Option<ImeTarget> {
        let field = self.fields.get(id)?;
        Some(ImeTarget {
            id: ImeTargetId {
                owner: self.owner,
                control: field.control,
            },
            cursor_area: field.input.ime_cursor_area(r),
        })
    }

    pub fn owns(&self, target: ImeTargetId) -> bool {
        self.owner == target.owner
    }

    /// Words from the input method, for the field `target` names. `current`
    /// says it is the one with the keyboard: another is only ever let go.
    pub fn ime(
        &mut self,
        engine: &mut TextEngine,
        target: ImeTargetId,
        current: bool,
        event: &winit::event::Ime,
    ) -> (bool, Option<FrondEvent>) {
        let Some(id) = self
            .fields
            .iter()
            .find(|(_, field)| field.control == target.control)
            .map(|(id, _)| id.clone())
        else {
            return (false, None);
        };
        let mut used = false;
        let event = self.change(&id, |input| {
            if matches!(event, winit::event::Ime::Disabled) {
                used = input.ime_cancel(engine);
            } else if current {
                used = input.ime(engine, event);
            }
        });
        (used, event)
    }

    pub fn draw(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        of: &Input,
        r: Rect,
        focused: bool,
    ) {
        if let Some(field) = self.fields.get_mut(&of.id) {
            field.input.draw(
                scene,
                root,
                engine,
                r,
                InputStyle::search(),
                of.placeholder.as_deref(),
                focused,
            );
        }
    }
}

fn said(id: &str, field: &Field) -> FrondEvent {
    FrondEvent::Input {
        id: id.to_owned(),
        value: field.input.raw_text().to_owned(),
    }
}
