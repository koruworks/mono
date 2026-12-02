// SPDX-License-Identifier: MPL-2.0

//! A local-files section composed from KoruNavList and SelectableList. Its
//! targets never masquerade as native document nodes.
use koru_api_client::directory_roots::{DirectoryEntryKind, DirectoryTarget};
use koru_draw::{geometry::Rect, icons, scene, text::TextEngine, theme};
use koru_ui::{
    nav_list::{NavItem, NavList},
    selectable_list::SelectableList,
};
use vello::{Scene, kurbo::Affine, peniko::Fill};
use winit::keyboard::{Key, NamedKey};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Add,
    Toggle(DirectoryTarget),
    Open(DirectoryTarget),
    OpenInApp(DirectoryTarget),
    RootMenu(DirectoryTarget, (f32, f32)),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub target: DirectoryTarget,
    pub name: String,
    pub depth: usize,
    pub kind: DirectoryEntryKind,
    pub expanded: bool,
    pub available: bool,
}

pub struct Tree {
    pub can_mutate: bool,
    pub enabled: bool,
    pub available: bool,
    pub rows: Vec<Row>,
    ids: Vec<u64>,
    next_id: u64,
    list: SelectableList,
    focused: bool,
    hover: Option<usize>,
    pub pointer_inside: bool,
}
impl Default for Tree {
    fn default() -> Self {
        Self {
            can_mutate: false,
            enabled: false,
            available: false,
            rows: Vec::new(),
            ids: Vec::new(),
            next_id: 1,
            list: SelectableList::new(NavList::ROW_H + NavList::ROW_GAP),
            focused: false,
            hover: None,
            pointer_inside: false,
        }
    }
}
impl Tree {
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        let selected = self
            .list
            .selected
            .checked_sub(1)
            .and_then(|index| self.rows.get(index))
            .map(|row| row.target.clone());
        let old: std::collections::HashMap<_, _> = self
            .rows
            .iter()
            .zip(&self.ids)
            .map(|(row, id)| (&row.target, *id))
            .collect();
        self.ids = rows
            .iter()
            .map(|row| {
                old.get(&row.target).copied().unwrap_or_else(|| {
                    let id = self.next_id;
                    self.next_id = self
                        .next_id
                        .checked_add(1)
                        .expect("directory row IDs exhausted");
                    id
                })
            })
            .collect();
        self.rows = rows;
        self.list.selected = selected
            .and_then(|target| self.rows.iter().position(|row| row.target == target))
            .map_or(0, |index| index + 1);
    }
    pub fn focus(&mut self, band: Rect) -> bool {
        if !self.enabled {
            return false;
        }
        self.focused = true;
        self.list.selected = self.list.selected.min(self.rows.len());
        self.list
            .ensure_visible(self.rows.len() + 1, (band.h - self.list.row_height).max(0.));
        true
    }
    pub fn reveal(&mut self, target: &DirectoryTarget, band: Rect) -> bool {
        let Some(index) = self.rows.iter().position(|row| &row.target == target) else {
            return false;
        };
        self.list.selected = index + 1;
        self.focus(band)
    }
    fn row_rect(&self, band: Rect, index: usize) -> Rect {
        Rect::new(
            band.x,
            self.list.row_y(band.y + self.list.row_height, index),
            band.w,
            self.list.row_height,
        )
    }
    pub fn has_focus(&self) -> bool {
        self.focused
    }
    pub fn root_menu(&self, band: Rect) -> Option<Action> {
        let row = self.rows.get(self.list.selected.checked_sub(1)?)?;
        if row.depth != 0 && !(self.can_mutate && row.available) {
            return None;
        }
        let rect = self.row_rect(band, self.list.selected);
        Some(Action::RootMenu(
            row.target.clone(),
            (rect.x + theme::NAV_PAD, rect.y + rect.h),
        ))
    }
    pub fn context(&mut self, band: Rect, x: f32, y: f32) -> Option<Action> {
        if !self.enabled || !band.contains(x, y) {
            return None;
        }
        self.list.selected =
            self.list
                .row_at(band.y + self.list.row_height, y, self.rows.len() + 1)?;
        self.focused = true;
        self.root_menu(band).map(|action| match action {
            Action::RootMenu(target, _) => Action::RootMenu(target, (x, y)),
            other => other,
        })
    }
    pub fn clear_focus(&mut self) -> bool {
        std::mem::take(&mut self.focused)
    }
    pub fn height(&self, available: f32) -> f32 {
        if !self.enabled {
            return 0.;
        }
        ((self.rows.len() + 2) as f32 * self.list.row_height)
            .min(available * 0.45)
            .max(0.)
    }
    fn action(&self, index: usize) -> Option<Action> {
        if index == 0 {
            return self.available.then_some(Action::Add);
        }
        let row = self.rows.get(index - 1)?;
        if !row.available {
            return (row.kind != DirectoryEntryKind::Directory)
                .then(|| Action::OpenInApp(row.target.clone()));
        }
        Some(match row.kind {
            DirectoryEntryKind::Directory => Action::Toggle(row.target.clone()),
            DirectoryEntryKind::File => Action::Open(row.target.clone()),
            DirectoryEntryKind::Link => Action::OpenInApp(row.target.clone()),
        })
    }
    pub fn press(&mut self, band: Rect, x: f32, y: f32) -> Option<Action> {
        self.focused = band.contains(x, y);
        if !self.focused {
            return None;
        }
        let index = self
            .list
            .row_at(band.y + self.list.row_height, y, self.rows.len() + 1)?;
        self.list.selected = index;
        self.action(index)
    }
    pub fn hover(&mut self, band: Rect, x: f32, y: f32) -> bool {
        self.pointer_inside = band.contains(x, y);
        let next = self
            .pointer_inside
            .then(|| {
                self.list
                    .row_at(band.y + self.list.row_height, y, self.rows.len() + 1)
            })
            .flatten();
        let changed = self.hover != next;
        self.hover = next;
        changed
    }
    pub fn scroll(&mut self, band: Rect, dy: f32) {
        self.list.scroll -= dy;
        self.list
            .clamp_scroll(self.rows.len() + 1, (band.h - self.list.row_height).max(0.));
    }
    pub fn key(&mut self, band: Rect, key: &Key) -> Option<Option<Action>> {
        if !self.focused {
            return None;
        }
        match key {
            Key::Named(NamedKey::ArrowUp) => {
                self.list
                    .step(-1, self.rows.len() + 1, band.h - self.list.row_height);
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.list
                    .step(1, self.rows.len() + 1, band.h - self.list.row_height);
            }
            Key::Named(NamedKey::Home) => {
                self.list.selected = 0;
                self.list
                    .ensure_visible(self.rows.len() + 1, band.h - self.list.row_height);
            }
            Key::Named(NamedKey::End) => {
                self.list.selected = self.rows.len();
                self.list
                    .ensure_visible(self.rows.len() + 1, band.h - self.list.row_height);
            }
            Key::Named(NamedKey::ArrowRight) => {
                if let Some(row) = self
                    .list
                    .selected
                    .checked_sub(1)
                    .and_then(|index| self.rows.get(index))
                    && row.kind == DirectoryEntryKind::Directory
                    && !row.expanded
                    && row.available
                {
                    return Some(Some(Action::Toggle(row.target.clone())));
                }
            }
            Key::Named(NamedKey::ArrowLeft) => {
                if let Some(row) = self
                    .list
                    .selected
                    .checked_sub(1)
                    .and_then(|index| self.rows.get(index))
                    && row.kind == DirectoryEntryKind::Directory
                    && row.expanded
                {
                    return Some(Some(Action::Toggle(row.target.clone())));
                }
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                return Some(self.action(self.list.selected));
            }
            Key::Named(NamedKey::Escape) => self.focused = false,
            // A local file selection must not send editing or native-node
            // mutation keys to the document behind the navigator.
            _ => return Some(None),
        }
        Some(None)
    }
    pub fn draw(&mut self, canvas: &mut Scene, root: Affine, engine: &mut TextEngine, band: Rect) {
        if !self.enabled || band.h <= 0. {
            return;
        }
        let p = theme::p();
        scene::fill(
            canvas,
            root,
            p.panel_bg,
            &scene::rect(band.x, band.y, band.w, band.h),
        );
        let heading = engine.simple_layout(
            koru_i18n::t(crate::format::lang(), koru_i18n::Key::DirectoryRootsTitle),
            theme::role::hint(),
        );
        scene::draw_layout_first_line(
            canvas,
            root,
            &heading,
            band.x + theme::NAV_PAD,
            band.y + theme::NAV_PAD,
            Some(p.text_dim),
        );
        let top = band.y + self.list.row_height;
        canvas.push_clip_layer(
            Fill::NonZero,
            root,
            &scene::rect(band.x, top, band.w, (band.h - self.list.row_height).max(0.)),
        );
        for index in self.visible_range(band) {
            let y = self.list.row_y(top, index);
            if y + self.list.row_height < top || y >= band.y + band.h {
                continue;
            }
            let (name, depth, kind, expanded, available) = if index == 0 {
                (
                    koru_i18n::t(
                        crate::format::lang(),
                        if self.available {
                            koru_i18n::Key::DirectoryAddFolder
                        } else {
                            koru_i18n::Key::DirectoryUnavailable
                        },
                    ),
                    0,
                    None,
                    false,
                    self.available,
                )
            } else {
                let row = &self.rows[index - 1];
                (
                    row.name.as_str(),
                    row.depth,
                    Some(row.kind),
                    row.expanded,
                    row.available,
                )
            };
            let mut item = NavItem::new(name).with_attention(!available);
            item = match kind {
                None => item.with_add(),
                Some(DirectoryEntryKind::Directory) => item
                    .with_glyph(icons::FOLDER)
                    .with_trailing(if expanded { "−" } else { "+" }),
                Some(DirectoryEntryKind::Link) => item.with_glyph(icons::LINK),
                Some(DirectoryEntryKind::File) => item.with_glyph(icons::FILE),
            };
            if !available {
                item = item.with_trailing(koru_i18n::t(
                    crate::format::lang(),
                    koru_i18n::Key::DirectoryUnavailable,
                ));
            }
            let inset = depth as f32 * theme::NAV_PAD * 2.;
            NavList::draw(
                canvas,
                root,
                engine,
                Rect::new(
                    band.x + inset,
                    y,
                    (band.w - inset).max(0.),
                    self.list.row_height,
                ),
                &[item],
                None,
                (self.hover == Some(index)).then_some(0),
                (self.focused && self.list.selected == index).then_some(0),
            );
        }
        canvas.pop_layer();
    }

    fn visible_range(&self, band: Rect) -> std::ops::Range<usize> {
        let start = (self.list.scroll / self.list.row_height).floor().max(0.) as usize;
        let end = (start
            + ((band.h - self.list.row_height).max(0.) / self.list.row_height).ceil() as usize
            + 1)
        .min(self.rows.len() + 1);
        start.min(end)..end
    }
}

mod accessibility;

#[cfg(test)]
mod tests;
