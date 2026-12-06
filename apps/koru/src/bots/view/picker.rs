// SPDX-License-Identifier: MPL-2.0

//! **Adding a selected page** (Bots P1.8 S5): *Add a page…* opens the
//! shared entity picker — the one the `@` list and the Tasks page's *Add
//! existing* use (`koru_editor::components::entity_picker`) — over the
//! access card, searching **only the Bot's home workspace**, because the
//! owner takes no page from another (`normalize_pages`). The window feeds
//! it the way it feeds the Tasks page's: the scope, its recents and the
//! search service's answers (`MainView::sync_bot_page_picker`). A page
//! picked goes into the unsaved access choice; nothing is sent until
//! *Save*. The create form (S8) opens the same picker for its selected
//! pages and, under *Choose a page…*, for an existing role page.
//! Library Knowledge uses its own destination and draft; adding context
//! never changes the access card's selected-page grants. The quick setup's
//! *Browse workspace…* (QUESTIONS O155, [`super::onboard`]) is a third door
//! to the same Knowledge: a page picked there is added and saved at once.

use koru_ai_core::bots::BotPage;
use koru_draw::geometry::Rect;
use koru_editor::components::Outcome;
use koru_editor::components::entity_picker::{DocumentChoice, EntityPicker, WorkspaceChoice};
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};

use super::BotView;
use super::region::ADD_PAGE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Access,
    Role,
    Knowledge,
    Memory,
}

impl BotView {
    /// Open the picker under *Add a page…*.
    pub(super) fn open_page_picker(&mut self) {
        self.picker = Some(Box::new(crate::input_engine::with(EntityPicker::for_link)));
        self.picker_hover = None;
        self.picker_destination = Destination::Access;
    }

    /// **Open the picker under *Choose a page…*** (S8): the create form's
    /// existing role page, from the same home workspace.
    pub(super) fn open_role_picker(&mut self) {
        self.open_page_picker();
        self.picker_destination = Destination::Role;
    }

    pub(super) fn open_knowledge_picker(&mut self) {
        self.open_page_picker();
        self.picker_destination = Destination::Knowledge;
    }

    pub(super) fn open_memory_picker(&mut self) {
        self.open_page_picker();
        self.picker_destination = Destination::Memory;
    }

    /// The control the picker opens under, and the keyboard goes back to.
    fn picker_anchor(&self) -> koru_draw::el::Key {
        match self.picker_destination {
            Destination::Role => super::create::CHOOSE_ROLE_PAGE,
            Destination::Access => ADD_PAGE,
            Destination::Knowledge => super::library::ADD,
            Destination::Memory => super::memory::CHOOSE,
        }
    }

    pub(crate) fn page_picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// Close it; the keyboard goes back to *Add a page…*.
    fn close_page_picker(&mut self) {
        self.picker = None;
        self.picker_hover = None;
        if self.form_open() {
            self.focus = Some(self.picker_anchor());
        }
    }

    /// The picker's panel: under *Add a page…*, kept inside the tab.
    fn picker_rect(&self) -> Rect {
        let anchor = self
            .with_frame(|_, frame| frame.node(self.picker_anchor()).map(|node| node.rect))
            .unwrap_or_else(|| Rect::new(0.0, 0.0, 0.0, 0.0));
        let height = self.picker.as_deref().map_or(0.0, EntityPicker::height);
        let w = koru_draw::theme::PANEL_W;
        let gap = koru_draw::theme::Space::S1.px(koru_draw::theme::Profile::Desktop);
        let x = anchor.x.min(self.size.0 - w - gap).max(gap);
        let y = (anchor.y + anchor.h + gap)
            .min(self.size.1 - height - gap)
            .max(gap);
        Rect::new(x, y, w, height)
    }

    /// **The scope the picker searches**: the Bot's home workspace alone.
    /// `true` when it changed what is owed.
    pub(crate) fn set_picker_context(&mut self, workspaces: Vec<WorkspaceChoice>) -> bool {
        let Some(home) = self.home() else {
            return false;
        };
        let home = koru_core::WorkspaceId::from_uuid(home.as_uuid());
        let only: Vec<WorkspaceChoice> = workspaces
            .into_iter()
            .filter(|workspace| workspace.id == home)
            .collect();
        self.picker
            .as_deref_mut()
            .is_some_and(|picker| picker.set_context(home, only))
    }

    /// Hits as the picker may offer them: not a page already selected, with a
    /// concise explanation if every matching page was filtered out.
    fn filter_picker_hits(
        &self,
        hits: Vec<DocumentChoice>,
    ) -> (Vec<DocumentChoice>, Option<String>) {
        let mut hidden_knowledge = false;
        let mut hidden_role = false;
        let mut hidden_memory = false;
        let mut hidden_access = false;
        let mut kept = Vec::with_capacity(hits.len());

        let access_ids: Vec<uuid::Uuid> = match self.picker_destination {
            Destination::Access => self
                .pages_shown()
                .iter()
                .map(|page| page.document.as_uuid())
                .collect(),
            _ => Vec::new(),
        };
        let knowledge_ids: Vec<uuid::Uuid> = self
            .library
            .pages()
            .iter()
            .chain(self.library.held().iter().flat_map(|h| h.knowledge.iter()))
            .map(|page| page.document.as_uuid())
            .collect();
        let role_id = self.library.held().map(|h| h.role.document.as_uuid());
        let memory_id = self
            .library
            .held()
            .and_then(|h| h.memory.as_ref())
            .map(|p| p.document.as_uuid());

        for hit in hits {
            let id = hit.target.document.as_uuid();
            match self.picker_destination {
                Destination::Access => {
                    if access_ids.contains(&id) {
                        hidden_access = true;
                        continue;
                    }
                }
                Destination::Role => {}
                Destination::Knowledge => {
                    if memory_id == Some(id) {
                        hidden_memory = true;
                        continue;
                    }
                    if self
                        .library
                        .pages()
                        .iter()
                        .any(|page| page.document.as_uuid() == id)
                    {
                        hidden_knowledge = true;
                        continue;
                    }
                }
                Destination::Memory => {
                    if self.library.held().is_none() {
                        continue;
                    }
                    if role_id == Some(id) {
                        hidden_role = true;
                        continue;
                    }
                    if memory_id == Some(id) {
                        hidden_memory = true;
                        continue;
                    }
                    if knowledge_ids.contains(&id) {
                        hidden_knowledge = true;
                        continue;
                    }
                }
            }
            kept.push(hit);
        }

        let note = if kept.is_empty() {
            match (hidden_knowledge, hidden_role, hidden_memory, hidden_access) {
                (true, false, false, false) if self.picker_destination == Destination::Memory => {
                    Some("Already in Knowledge — remove it there first.".into())
                }
                (true, false, false, false) => Some("Already attached as Knowledge.".into()),
                (false, true, false, false) => Some("Already this Bot's Role page.".into()),
                (false, false, true, false) => Some("Already this Bot's Memory page.".into()),
                (false, false, false, true) => Some("Already in selected pages.".into()),
                (false, false, false, false) => None,
                _ => Some("Matching pages are already attached to this Bot.".into()),
            }
        } else {
            None
        };
        (kept, note)
    }

    /// The window's recents, while nothing is typed.
    pub(crate) fn feed_picker_recents(&mut self, hits: Vec<DocumentChoice>) -> bool {
        let (hits, note) = self.filter_picker_hits(hits);
        self.picker.as_deref_mut().is_some_and(|picker| {
            let mut changed = picker.set_empty_note(note);
            changed |= picker.set_recent_results(hits);
            changed
        })
    }

    /// The search the picker owes, if any.
    pub(crate) fn take_picker_search(
        &mut self,
    ) -> Option<koru_editor::components::entity_picker::EntitySearchRequest> {
        self.picker
            .as_deref_mut()
            .and_then(EntityPicker::take_request)
    }

    /// The search service's answer for what was typed.
    pub(crate) fn set_picker_results(
        &mut self,
        hits: Vec<DocumentChoice>,
        unavailable: bool,
    ) -> bool {
        let (hits, note) = self.filter_picker_hits(hits);
        match self.picker.as_deref_mut() {
            Some(picker) => {
                picker.set_empty_note(note);
                picker.set_results(hits, unavailable);
                true
            }
            None => false,
        }
    }

    /// What the picker said: a page picked joins the unsaved access choice
    /// and the picker goes; anything else leaves it up.
    fn finish_picker(&mut self, outcome: Outcome) {
        if let Outcome::Commit(spec) = outcome
            && let Some(target) = spec.document
            && let Some(home) = self.home()
        {
            let page = BotPage {
                workspace: home,
                document: koru_ai_core::DocumentId::from_uuid(target.document.as_uuid()),
            };
            match self.create.as_deref_mut() {
                // The create form's (S8): its role page, or a selected one.
                Some(create) if self.picker_destination == Destination::Role => {
                    create.form.choose_existing(page);
                }
                Some(create) => {
                    create.form.add_page(page);
                }
                None if self.picker_destination == Destination::Memory => {
                    self.choose_memory_page(page);
                }
                None => {
                    if self.picker_destination == Destination::Knowledge {
                        if !self.settings.delivering()
                            && let Some(bot) = self.settings.bot()
                        {
                            self.library.add(bot, page);
                        }
                    } else {
                        self.settings.add_page(page);
                    }
                }
            }
            self.close_page_picker();
        }
    }

    /// A key while the picker is up: all of them are its.
    pub(super) fn picker_key(
        &mut self,
        key: &WinitKey,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if matches!(key, WinitKey::Named(NamedKey::Escape)) {
            self.close_page_picker();
            return true;
        }
        let Some(picker) = self.picker.as_deref_mut() else {
            return false;
        };
        let outcome = crate::input_engine::with(|engine| picker.key_full(engine, key, text, mods));
        self.finish_picker(outcome);
        true
    }

    /// A press while the picker is up: inside it, the picker's; outside it,
    /// it closes.
    pub(super) fn picker_press(&mut self, x: f32, y: f32) -> bool {
        let panel = self.picker_rect();
        if !panel.contains(x, y) {
            self.close_page_picker();
            return true;
        }
        let (lx, ly) = (x - panel.x, y - panel.y);
        let Some(picker) = self.picker.as_deref_mut() else {
            return false;
        };
        if ly < picker.field_band() {
            crate::input_engine::with(|engine| picker.click_field(engine, lx, panel.w));
            return true;
        }
        if picker.scrolls() && picker.scrollbar_track(panel.w).contains(lx, ly) {
            picker.press_scrollbar(panel.w, ly);
            return true;
        }
        let outcome = picker.click(lx, ly, panel.w);
        self.finish_picker(outcome);
        true
    }

    pub(super) fn picker_move(&mut self, x: f32, y: f32) -> bool {
        let panel = self.picker_rect();
        let Some(picker) = self.picker.as_deref_mut() else {
            return false;
        };
        if picker.is_dragging_scrollbar() {
            picker.drag_scrollbar(panel.w, y - panel.y);
            return true;
        }
        let hover = panel
            .contains(x, y)
            .then(|| picker.item_at(y - panel.y))
            .flatten();
        let changed = hover != self.picker_hover;
        self.picker_hover = hover;
        changed
    }

    pub(super) fn picker_release(&mut self) -> bool {
        self.picker
            .as_deref_mut()
            .is_some_and(EntityPicker::stop_scrollbar_drag)
    }

    pub(super) fn picker_scroll(&mut self, delta: MouseScrollDelta) {
        if let Some(picker) = self.picker.as_deref_mut() {
            let rows = match delta {
                MouseScrollDelta::LineDelta(_, y) => -(y.signum() as isize) * 2,
                MouseScrollDelta::PixelDelta(p) => -(p.y.signum() as isize),
            };
            picker.scroll_rows(rows);
        }
    }

    /// Paint the picker over the region: the shared standalone picker's
    /// own drawing.
    pub(super) fn paint_picker(&mut self, scene: &mut Scene, root: Affine) {
        if self.picker.is_none() {
            return;
        }
        let panel = self.picker_rect();
        let hover = self.picker_hover;
        if let Some(picker) = self.picker.as_deref_mut() {
            crate::input_engine::with(|engine| {
                koru_editor::components::draw::draw_standalone_entity_picker(
                    scene,
                    root,
                    engine,
                    picker,
                    (panel.x, panel.y),
                    hover,
                );
            });
        }
    }
}
