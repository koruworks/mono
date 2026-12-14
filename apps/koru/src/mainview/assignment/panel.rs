// SPDX-License-Identifier: MPL-2.0

//! The same ordered rows drive keyboard focus, scroll, hit testing and paint.

use super::*;
mod accessibility;
use koru_draw::{face::Face, scene};
use koru_ui::{
    button::{ActionButton, ActionStyle},
    text_input::InputStyle,
};
use vello::{Scene, kurbo::Affine};
use winit::keyboard::{Key as Input, ModifiersState, NamedKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Bots,
    Compose,
    Context,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Choose(usize),
    Address(usize),
    RemoveBot(usize),
    Go(Page),
    New,
    Input,
    Remove(usize),
    RemoveFile(usize),
    Context(usize),
    Files,
    Cancel,
    Submit,
    Retry,
}

struct Row {
    text: String,
    action: Option<Action>,
    face: Option<u8>,
    error: bool,
}

impl Row {
    fn button(text: impl Into<String>, action: Action) -> Self {
        Self {
            text: text.into(),
            action: Some(action),
            face: None,
            error: false,
        }
    }

    fn hint(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            action: None,
            face: None,
            error: false,
        }
    }
}

impl Composer {
    pub(super) fn show_bots(&mut self, bots: &[Bot]) {
        self.page(Page::Bots);
        self.focus = bots
            .iter()
            .position(|bot| !self.draft.includes(bot.id))
            .map(Action::Choose)
            .unwrap_or(if self.draft.bots.is_empty() {
                Action::Cancel
            } else {
                Action::Go(Page::Compose)
            });
    }

    pub(super) fn page(&mut self, page: Page) {
        self.page = page;
        self.focus = match page {
            Page::Compose => Action::Input,
            Page::Bots => Action::Choose(0),
            Page::Context => Action::Files,
        };
        self.offset = 0;
        self.hits.clear();
    }

    fn rows(&self, owner: &Assignments, lang: koru_i18n::Lang) -> Vec<Row> {
        let label = |key| t(lang, key);
        let mut rows = Vec::new();
        let back = if !self.draft.bots.is_empty() {
            Action::Go(Page::Compose)
        } else {
            Action::Cancel
        };
        match self.page {
            Page::Bots => {
                rows.push(Row::hint(label(if self.draft.bots.is_empty() {
                    Key::AssignToBot
                } else {
                    Key::RoomPaneAdd
                })));
                if owner.listing.is_some() {
                    rows.push(Row::hint(label(Key::AssignLoading)))
                } else if let Some(error) = owner.error {
                    rows.push(Row::button(label(error), Action::Retry));
                } else if owner.bots.is_empty() {
                    rows.push(Row::hint(label(Key::AssignCreateHint)));
                } else if owner.bots.iter().all(|bot| self.draft.includes(bot.id)) {
                    rows.push(Row::hint(label(Key::RoomPaneNoBots)));
                }
                for (i, b) in owner.bots.iter().enumerate() {
                    if self.draft.includes(b.id) {
                        continue;
                    }
                    let role = self
                        .pages
                        .iter()
                        .find(|p| p.document_id == b.role)
                        .map(|p| p.title.as_str())
                        .unwrap_or_default();
                    let mut row = Row::button(
                        if role.is_empty() {
                            b.name.clone()
                        } else {
                            format!("{} · {role}", b.name)
                        },
                        Action::Choose(i),
                    );
                    row.face = Some(b.avatar);
                    rows.push(row);
                }
                rows.push(Row::button(label(Key::BotsNewBot), Action::New));
                rows.push(Row::button(label(Key::Back), back));
            }
            Page::Context => {
                rows.push(Row::button(label(Key::Back), back));
                rows.push(Row::button(label(Key::AssignAddFiles), Action::Files));
                for (i, page) in self.pages.iter().enumerate() {
                    let active = self
                        .draft
                        .context
                        .iter()
                        .any(|p| p.document_id == page.document_id);
                    rows.push(Row::button(
                        if active {
                            format!("✓ {}", page.title)
                        } else {
                            page.title.clone()
                        },
                        Action::Context(i),
                    ));
                }
            }
            Page::Compose => {
                let count = self.draft.bots.len();
                let shared = count > 1;
                for (index, bot) in self.draft.bots.iter().enumerate() {
                    let mut row = if shared {
                        let order = self
                            .draft
                            .mentions
                            .iter()
                            .position(|id| *id == bot.id)
                            .map(|i| format!("{} · ", i + 1))
                            .unwrap_or_default();
                        let lead = if index == 0 {
                            format!("{} · ", label(Key::RoomPaneLead))
                        } else {
                            String::new()
                        };
                        Row::button(
                            format!("{order}{lead}@{}", bot.name),
                            Action::Address(index),
                        )
                    } else {
                        Row::hint(format!("{}{}", label(Key::AssignToBot), bot.name))
                    };
                    row.face = Some(bot.avatar);
                    rows.push(row);
                    rows.push(Row::button(
                        koru_i18n::fill(label(Key::AssignRoomRemove), &[&bot.name]),
                        Action::RemoveBot(index),
                    ));
                }
                if count < work::MAX_BOTS {
                    rows.push(Row::button(
                        format!("+ {}", label(Key::RoomPaneAdd)),
                        Action::Go(Page::Bots),
                    ));
                }
                if shared {
                    rows.push(Row::hint(label(Key::AssignRoomRouting)));
                }
                rows.push(Row::hint(format!(
                    "“{}”",
                    self.draft
                        .entity
                        .excerpt_snapshot
                        .replace(['\r', '\n'], " ")
                )));
                rows.push(Row::button(label(Key::AssignHint), Action::Input));
                if !self.draft.context.is_empty() || !self.draft.files.is_empty() {
                    rows.push(Row::hint(label(Key::AssignAttached)));
                }
                for (i, page) in self.draft.context.iter().enumerate() {
                    rows.push(Row::button(format!("×  {}", page.title), Action::Remove(i)));
                }
                for (i, file) in self.draft.files.iter().enumerate() {
                    rows.push(Row::button(
                        format!("×  {}", file.name),
                        Action::RemoveFile(i),
                    ));
                }
                rows.push(Row::button(
                    label(Key::AiComposerAddContext),
                    Action::Go(Page::Context),
                ));
                if let Some(error) = self.error {
                    rows.push(Row {
                        error: true,
                        ..Row::hint(label(error))
                    });
                } else if shared {
                    rows.push(Row::hint(koru_i18n::fill(
                        label(Key::AssignRoomShared),
                        &[&count.to_string()],
                    )));
                } else {
                    rows.push(Row::hint(label(Key::AssignFootnote)));
                }
                rows.push(Row::button(label(Key::DelegateCancel), Action::Cancel));
                rows.push(Row::button(
                    label(if self.job.is_some() {
                        Key::AssignLoading
                    } else if shared {
                        Key::AssignRoomStart
                    } else {
                        Key::AssignAction
                    }),
                    Action::Submit,
                ));
            }
        }
        rows
    }
}

const PAD: f32 = theme::Space::S3.px(theme::Profile::Desktop);
const ROW: f32 = ActionButton::H + theme::Space::S1_5.px(theme::Profile::Desktop);
const GAP: f32 = theme::Space::S1.px(theme::Profile::Desktop);
fn visible(view: Rect) -> usize {
    (((view.h - 4. * PAD) / ROW).floor() as usize).max(1)
}

/// Shared by paint and accessibility, including the initial frame before
/// the pointer hit list has been laid out.
struct Layout {
    bounds: Rect,
    first: usize,
    count: usize,
    rtl: bool,
    columns: usize,
    members: usize,
    header: usize,
    paired_footer: Option<usize>,
}

impl Layout {
    fn new(m: &Composer, viewport: (f32, f32), rtl: bool, len: usize) -> Self {
        let view = Rect::new(0., 0., viewport.0, viewport.1);
        let composing = m.page == Page::Compose;
        let width = (view.w - 2. * PAD).clamp(1., if composing { 580. } else { 440. });
        let columns = if width >= 560. {
            3
        } else if width >= 390. {
            2
        } else {
            1
        };
        let members = if composing { m.draft.bots.len() } else { 0 };
        let header = if composing {
            members * 2 + usize::from(members < work::MAX_BOTS)
        } else {
            0
        };
        let paired_footer = (composing && width >= 300.).then(|| len - 2);
        let lines = len - header + (header - members).div_ceil(columns)
            - usize::from(paired_footer.is_some());
        let count = lines.min(visible(view));
        let height = count as f32 * ROW + 2. * PAD;
        let x = (if rtl { m.anchor.0 - width } else { m.anchor.0 })
            .min(view.w - width - PAD)
            .max(PAD);
        let y = (m.anchor.1 + PAD).min(view.h - height - PAD).max(PAD);
        let mut layout = Self {
            bounds: Rect::new(x, y, width, height),
            count,
            first: m.offset.min(lines - count),
            rtl,
            columns,
            members,
            header,
            paired_footer,
        };
        if composing && m.focus == Action::Input && m.hits.is_empty() && m.offset == 0 {
            let input = header + usize::from(members > 1) + 1;
            layout.first = layout.reveal(input);
        }
        layout
    }

    fn line(&self, index: usize) -> usize {
        if index < self.header {
            (index / 2) / self.columns
        } else {
            index - self.header + (self.header - self.members).div_ceil(self.columns)
                - usize::from(self.paired_footer.is_some_and(|i| index > i))
        }
    }

    fn reveal(&self, index: usize) -> usize {
        let line = self.line(index);
        self.first
            .clamp((line + 1).saturating_sub(self.count), line)
    }

    fn row(&self, index: usize) -> Option<Rect> {
        let i = self.line(index).checked_sub(self.first)?;
        (i < self.count).then(|| {
            let available = (self.bounds.w - 2. * PAD).max(1.);
            let (columns, column) = if index < self.header {
                (self.columns, index / 2 % self.columns)
            } else if let Some(first) = self.paired_footer.filter(|first| index >= *first) {
                (2, index - first)
            } else {
                (1, 0)
            };
            let stride = (available + GAP) / columns as f32;
            let mut start = column as f32 * stride;
            let mut width = stride - GAP;
            if index < self.members * 2 {
                let remove = (ROW - GAP).min(width * 0.25);
                if index % 2 == 1 {
                    start += width - remove;
                    width = remove;
                } else {
                    width -= remove;
                }
            }
            if self.rtl {
                start = available - start - width;
            }
            Rect::new(
                self.bounds.x + PAD + start,
                self.bounds.y + PAD + i as f32 * ROW,
                width,
                ROW - GAP,
            )
        })
    }
}

impl Assignments {
    pub(in super::super) fn scroll(&mut self, delta: f32) -> bool {
        if let Some(m) = self.modal.as_mut() {
            m.offset = m
                .offset
                .saturating_add_signed(if delta > 0. { -1 } else { 1 });
        }
        true
    }
    fn step(&mut self, view: Rect, backward: bool) {
        let Some(m) = self.modal.as_ref() else { return };
        let rows = m.rows(self, crate::format::lang());
        let Some(m) = self.modal.as_mut() else { return };
        let start = rows
            .iter()
            .position(|r| r.action == Some(m.focus))
            .unwrap_or(0);
        for n in 1..=rows.len() {
            let i = (start + if backward { rows.len() - n } else { n }) % rows.len();
            if let Some(action) = rows[i].action {
                m.focus = action;
                m.offset = Layout::new(m, (view.w, view.h), false, rows.len()).reveal(i);
                break;
            }
        }
    }
}

impl MainView {
    pub(in super::super) fn assignment_ime_target(&self) -> Option<koru_workspace_host::ImeTarget> {
        let m = self.assignments.modal.as_ref()?;
        if m.page != Page::Compose || m.focus != Action::Input || m.job.is_some() {
            return None;
        }
        let (owner, control) = m.draft.id.as_u64_pair();
        Some(koru_workspace_host::ImeTarget {
            id: koru_workspace_host::ImeTargetId { owner, control },
            cursor_area: m.input.composition_rect().or_else(|| {
                m.hits
                    .iter()
                    .find(|(a, _)| *a == Action::Input)
                    .map(|(_, r)| *r)
            }),
        })
    }

    pub(in super::super) fn assignment_ime(&mut self, event: &winit::event::Ime) -> bool {
        use winit::event::Ime;
        let Some(m) = self.assignments.modal.as_mut() else {
            return false;
        };
        match event {
            Ime::Enabled => {}
            Ime::Preedit(text, _) if !text.is_empty() => {
                if !m.input.is_composing() {
                    m.input.begin_composition(&mut self.engine);
                }
                m.input.update_composition(&mut self.engine, text)
            }
            Ime::Commit(text) => m.input.commit_composition(&mut self.engine, text),
            Ime::Disabled | Ime::Preedit(..) => m.input.cancel_composition(&mut self.engine),
        }
        true
    }

    pub(in super::super) fn assignment_drag(&mut self, x: f32) -> bool {
        let Some(m) = self.assignments.modal.as_mut() else {
            return false;
        };
        if let Some((_, r)) = m.hits.iter().find(|(a, _)| *a == Action::Input) {
            m.input.drag(&mut self.engine, *r, x);
        }
        true
    }

    pub(in super::super) fn assignment_release(&mut self) -> bool {
        if let Some(m) = self.assignments.modal.as_mut() {
            m.input.release()
        }
        true
    }

    pub(in super::super) fn assignment_key(
        &mut self,
        key: &Input,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        let Some(m) = self.assignments.modal.as_mut() else {
            return false;
        };
        if m.job.is_some() {
            if matches!(key, Input::Named(NamedKey::Escape)) {
                self.assignment_action(Action::Cancel);
            }
            return true;
        }
        let action = match key {
            Input::Named(NamedKey::Escape)
                if !m.draft.bots.is_empty() && m.page != Page::Compose =>
            {
                Action::Go(Page::Compose)
            }
            Input::Named(NamedKey::Escape) => Action::Cancel,
            Input::Named(NamedKey::Enter)
                if (mods.control_key() || mods.super_key()) && m.page == Page::Compose =>
            {
                Action::Submit
            }
            Input::Named(NamedKey::Enter | NamedKey::Space) if m.focus != Action::Input => m.focus,
            Input::Named(NamedKey::Tab | NamedKey::ArrowUp | NamedKey::ArrowDown) => {
                let back = matches!(key, Input::Named(NamedKey::ArrowUp)) || mods.shift_key();
                self.assignments
                    .step(Rect::new(0., 0., self.viewport.0, self.viewport.1), back);
                return true;
            }
            _ => {
                if m.page == Page::Compose {
                    m.focus = Action::Input;
                    m.input.key(&mut self.engine, key, text, mods);
                }
                return true;
            }
        };
        self.assignment_action(action);
        true
    }

    pub(in super::super) fn assignment_click(&mut self, x: f32, y: f32) -> bool {
        let Some(m) = self.assignments.modal.as_mut() else {
            return false;
        };
        if let Some(&(action, rect)) = m.hits.iter().find(|(_, r)| r.contains(x, y)) {
            if m.job.is_some() && action != Action::Cancel {
                return true;
            }
            if action == Action::Input {
                m.input.click(&mut self.engine, rect, x, y);
            }
            self.assignment_action(action);
        } else if m.bounds.is_some_and(|r| !r.contains(x, y)) {
            self.assignment_action(Action::Cancel);
        }
        true
    }

    pub(in super::super) fn draw_assignment(&mut self, canvas: &mut Scene, root: Affine) {
        let Some(m) = self.assignments.modal.as_ref() else {
            return;
        };
        let rows = m.rows(&self.assignments, crate::format::lang());
        let Some(m) = self.assignments.modal.as_mut() else {
            return;
        };
        let rtl = crate::format::lang().is_rtl();
        let layout = Layout::new(m, self.viewport, rtl, rows.len());
        let Rect {
            x,
            y,
            w: width,
            h: height,
        } = layout.bounds;
        m.bounds = Some(layout.bounds);
        m.hits.clear();
        m.offset = layout.first;
        let _panel = scene::floating_panel_scope(
            canvas,
            root,
            x,
            y,
            width,
            height,
            &scene::Panel::popover(PAD),
        );
        let p = theme::p();
        let _column = koru_draw::inspect::scope(
            "Assignment composer",
            "column",
            root,
            scene::rect(x, y, width, height),
            |record| {
                record.property("padding", PAD, "Space::S3");
                record.property("gap", GAP, "Space::S1");
            },
        );
        for (i, row) in rows.iter().enumerate() {
            let Some(mut rect) = layout.row(i) else {
                continue;
            };
            let _row = koru_draw::inspect::scope(
                "Assignment control",
                "row",
                root,
                scene::rect(rect.x, rect.y, rect.w, rect.h),
                |_| {},
            );
            let hit = rect;
            if let Some(face) = row.face {
                let selected_member = m.page == Page::Compose;
                let diameter = if selected_member {
                    theme::IconSize::L.px(theme::Profile::Desktop).min(rect.h)
                } else {
                    rect.h
                };
                let at = Rect::new(
                    if rtl {
                        rect.x + rect.w - diameter
                    } else {
                        rect.x
                    },
                    rect.y + (rect.h - diameter) * 0.5,
                    diameter,
                    diameter,
                );
                let name = if selected_member {
                    m.draft.bots[i / 2].name.as_str()
                } else {
                    &row.text
                };
                Face::new(face, name).draw(canvas, root, &mut self.engine, at);
                if !rtl {
                    rect.x += diameter + GAP;
                }
                rect.w = (rect.w - diameter - GAP).max(1.);
            }
            if let Some(action) = row.action {
                m.hits.push((action, hit));
                let focused = m.focus == action;
                if action == Action::Input {
                    m.input.draw(
                        canvas,
                        root,
                        &mut self.engine,
                        rect,
                        InputStyle::form(focused),
                        Some(&row.text),
                        focused,
                    );
                } else if let Action::Address(index) = action {
                    let selected = m.draft.mentions.contains(&m.draft.bots[index].id);
                    let label = self.engine.elided(
                        &row.text,
                        theme::role::row(),
                        (rect.w - 2. * PAD).max(1.),
                    );
                    koru_ui::chip::Chip::new(&label, selected).draw(
                        canvas,
                        root,
                        &mut self.engine,
                        rect,
                        hit.contains(self.pointer.0, self.pointer.1),
                        focused,
                    );
                } else if matches!(action, Action::RemoveBot(_)) {
                    ActionButton::new("×", ActionStyle::Ghost, None).draw_focused(
                        canvas,
                        root,
                        &mut self.engine,
                        rect,
                        hit.contains(self.pointer.0, self.pointer.1),
                        focused,
                    );
                } else if matches!(action, Action::Remove(_) | Action::RemoveFile(_)) {
                    let label = self.engine.elided(
                        &row.text,
                        theme::role::row(),
                        (rect.w - 2. * PAD).max(1.),
                    );
                    let chip = koru_ui::chip::Chip::new(&label, false);
                    let width = chip.width(&mut self.engine).min(rect.w);
                    if rtl {
                        rect.x += rect.w - width;
                    }
                    rect.w = width;
                    m.hits.last_mut().unwrap().1 = rect;
                    chip.draw(
                        canvas,
                        root,
                        &mut self.engine,
                        rect,
                        rect.contains(self.pointer.0, self.pointer.1),
                        focused,
                    );
                } else {
                    let style = if action == Action::Submit {
                        ActionStyle::Primary
                    } else {
                        ActionStyle::Ghost
                    };
                    let label = self.engine.elided(
                        &row.text,
                        theme::role::ui(),
                        (rect.w - 2. * PAD).max(1.),
                    );
                    ActionButton::new(&label, style, None).draw_focused(
                        canvas,
                        root,
                        &mut self.engine,
                        rect,
                        hit.contains(self.pointer.0, self.pointer.1),
                        focused,
                    );
                }
            } else {
                let label = self.engine.elided(&row.text, theme::role::meta(), rect.w);
                let layout = self.engine.simple_layout(&label, theme::role::meta());
                let x = if rtl {
                    rect.x + rect.w - layout.width()
                } else {
                    rect.x
                };
                scene::draw_layout(
                    canvas,
                    root,
                    &layout,
                    x,
                    rect.y + theme::Space::S1_5.px(theme::Profile::Desktop),
                    Some(if row.error { p.close_hover } else { p.text_dim }),
                );
            }
        }
    }
}
