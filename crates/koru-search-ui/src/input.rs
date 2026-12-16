// SPDX-License-Identifier: MPL-2.0

//! Keys and the pointer.

use crate::*;

impl SearchSurface {
    pub(crate) fn edit_query(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState) {
        let before = self.query.raw_text().to_owned();
        let debug_input = koru_ui::keys::debug::enabled();
        if debug_input {
            koru_ui::keys::debug::write(format_args!(
                "[Koru][input][pid={}] search input begin key={} text={} mods={} bytes_before={}",
                std::process::id(),
                koru_ui::keys::debug::key_of(key),
                koru_ui::keys::debug::text_of(text),
                koru_ui::keys::debug::mods_of(mods),
                before.len(),
            ));
        }
        self.query.key(&mut self.engine, key, text, mods);
        let changed = self.query.raw_text() != before;
        if debug_input {
            koru_ui::keys::debug::write(format_args!(
                "[Koru][input][pid={}] search input complete changed={} bytes_after={} byte_delta={}",
                std::process::id(),
                changed,
                self.query.raw_text().len(),
                self.query.raw_text().len() as isize - before.len() as isize,
            ));
        }
        if changed {
            self.query_changed();
        }
        // **After the close above, not before it.** A keystroke closes any
        // open menu; the completion then decides for itself whether the caret
        // is still in a `#tag`. It also runs when the text did *not* change,
        // because an arrow key moves the caret out of one token and into
        // another without touching a character.
        self.refresh_completions();
    }

    /// Everything an authored query edit invalidates, whether it came from a
    /// key, paste, completion, or a final dictation transcript.
    pub(crate) fn query_changed(&mut self) {
        remember_session_query(self.query.raw_text());
        self.list.selected = 0;
        self.list.scroll = 0.0;
        self.selected_recent_query = None;
        self.selected_create = None;
        self.clear_selection_memory();
        self.menu = SearchMenu::None;
        self.refresh();
    }

    pub(crate) fn set_query_text(&mut self, text: &str) {
        self.query.set_text(&mut self.engine, text);
        self.selected_recent_query = None;
        self.clear_selection_memory();
        remember_session_query(self.query.raw_text());
    }

    pub fn key(&mut self, key: &Key, text: Option<&str>, mods: ModifiersState) -> bool {
        let command_modifier = mods.control_key() || mods.super_key() || mods.alt_key();
        // Recover modified editing keys before interpreting Ctrl+letter
        // shortcuts: ASCII Backspace is U+0008 and must remain an editing key.
        let recovered_editing_key = koru_ui::keys::recover_modified_editing_key(key, mods);
        let key = recovered_editing_key.as_ref().unwrap_or(key);
        // A recovered U+0008/U+007F belongs to Backspace, not shortcut text.
        // Passing that original text to `ctrl_letter` would classify the edit
        // as a letter shortcut before the shared input sees it.
        let named_modified_editing_key = (mods.control_key() || mods.super_key())
            && matches!(key, Key::Named(NamedKey::Backspace | NamedKey::Delete));
        let shortcut_text = if recovered_editing_key.is_some() || named_modified_editing_key {
            None
        } else {
            text
        };
        let control_letter = if mods.control_key() || mods.super_key() {
            koru_ui::keys::ctrl_letter(key, shortcut_text)
        } else {
            None
        };
        if koru_ui::keys::debug::enabled() {
            koru_ui::keys::debug::write(format_args!(
                "[Koru][input][pid={}] search receive key={} text={} mods={} recovered_editing={} shortcut_text={} control_letter={:?} bytes={}",
                std::process::id(),
                koru_ui::keys::debug::key_of(key),
                koru_ui::keys::debug::text_of(text),
                koru_ui::keys::debug::mods_of(mods),
                recovered_editing_key.is_some(),
                koru_ui::keys::debug::text_of(shortcut_text),
                control_letter,
                self.query.raw_text().len(),
            ));
        }
        // **The line's keys while the keyboard is on it** — before Escape's
        // usual meaning, which would clear the query instead of leaving the
        // line.
        if self.menu == SearchMenu::None
            && let Some(handled) = self.offer_key(key, mods)
        {
            return handled;
        }
        if matches!(key, Key::Named(NamedKey::Escape)) {
            if self.menu == SearchMenu::Tags {
                // Its own close, so the token and the hits go with the panel.
                self.close_tag_completion();
            } else if self.menu == SearchMenu::Filters {
                self.close_filter_completion();
            } else if self.menu != SearchMenu::None {
                self.menu = SearchMenu::None;
            } else if !self.query.is_empty() {
                self.set_query_text("");
                self.refresh();
            } else {
                self.window_request = Some(WindowRequest::Close);
            }
            return true;
        }
        // **The calendar owns the keyboard while it is open**, every key of
        // it. That is what makes `2w`, `+3d` and `sept 10` typable into its
        // phrase box — a chord left to the surface would be a character the
        // box never receives, and the field's own Ctrl+A and Ctrl+V belong to
        // whoever has the caret. Escape, above, is the way out.
        if self.temporal.is_some() {
            let now = Instant::now();
            let outcome = self.temporal.as_mut().expect("just checked").key(
                &mut self.engine,
                key,
                text,
                mods,
                now,
            );
            match outcome {
                due_picker::Picked::Consumed => {}
                due_picker::Picked::Commit(written) => self.commit_temporal(written),
                // Backspacing out of `/due ` is editing the query, not driving
                // a calendar: the picker closes and the box gets the key.
                due_picker::Picked::Released => {
                    self.close_filter_completion();
                    self.edit_query(key, text, mods);
                }
            }
            return true;
        }
        if (mods.control_key() || mods.super_key())
            && !mods.shift_key()
            && !mods.alt_key()
            && matches!(key, Key::Named(NamedKey::Space))
            && self.toggle_scope()
        {
            return true;
        }
        // **Before the results list sees any of these.** While the completion
        // is up it owns Up, Down, Enter, Tab and Escape; the hit the results
        // list has selected must not move underneath it.
        if matches!(self.menu, SearchMenu::Tags | SearchMenu::Filters) {
            let rows = self.menu_row_count();
            // A hint row is not a choice, so the arrows have nothing to move
            // and Enter accepts what is already typed.
            let selectable = self.menu != SearchMenu::Filters || !self.filter_is_hint();
            match key {
                Key::Named(NamedKey::ArrowDown) if rows > 0 && selectable => {
                    let current = self.menu_selected.unwrap_or(rows - 1);
                    self.menu_selected = Some((current + 1) % rows);
                    return true;
                }
                Key::Named(NamedKey::ArrowUp) if rows > 0 && selectable => {
                    let current = self.menu_selected.unwrap_or(0);
                    self.menu_selected = Some((current + rows - 1) % rows);
                    return true;
                }
                Key::Named(NamedKey::Enter) | Key::Named(NamedKey::Tab) => {
                    match self.menu_selected {
                        Some(row) => self.activate_popover_row(row),
                        // Nothing highlighted means a field: accepting is
                        // simply getting the panel out of the way.
                        None => self.close_filter_completion(),
                    }
                    return true;
                }
                Key::Named(NamedKey::Escape) => {
                    // Closes the list and changes **no text** — there is
                    // nothing to undo, because nothing was written.
                    self.close_tag_completion();
                    self.close_filter_completion();
                    return true;
                }
                _ => {}
            }
        }
        // **The sort and workspaces menus take the keyboard while open**:
        // the arrows move, round the ends, and Enter chooses. They used to
        // answer the pointer only, so Ctrl+O opened a menu the keyboard
        // could not use.
        if matches!(self.menu, SearchMenu::Sort | SearchMenu::Workspaces) {
            let rows = self.menu_row_count();
            match key {
                Key::Named(NamedKey::ArrowDown) if rows > 0 => {
                    let current = self.menu_selected.unwrap_or(rows - 1);
                    self.menu_selected = Some((current + 1) % rows);
                    return true;
                }
                Key::Named(NamedKey::ArrowUp) if rows > 0 => {
                    let current = self.menu_selected.unwrap_or(0);
                    self.menu_selected = Some((current + rows - 1) % rows);
                    return true;
                }
                Key::Named(NamedKey::Enter) => {
                    if let Some(row) = self.menu_selected {
                        self.activate_popover_row(row);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if self.menu == SearchMenu::Profiles {
            match key {
                Key::Named(NamedKey::ArrowDown) => {
                    self.step_profile_menu(1);
                    return true;
                }
                Key::Named(NamedKey::ArrowUp) => {
                    self.step_profile_menu(-1);
                    return true;
                }
                Key::Named(NamedKey::Enter) => {
                    if let Some(row) = self.menu_selected {
                        self.activate_popover_row(row);
                    }
                    return true;
                }
                _ => {}
            }
        }
        if control_letter == Some('o') {
            if self.menu == SearchMenu::Sort {
                self.menu = SearchMenu::None;
            } else {
                self.open_menu(SearchMenu::Sort);
            }
            return true;
        }
        // The workspaces filter, where there is one to open: a search in one
        // workspace has nothing to filter until it is widened.
        if control_letter == Some('f') && !mods.shift_key() {
            if matches!(self.scope, SearchScope::Global) {
                self.open_menu(SearchMenu::Workspaces);
            }
            return true;
        }
        if control_letter == Some('p') && mods.alt_key() && !mods.shift_key() {
            if !PROFILE_PICKER {
                return true;
            }
            self.open_menu(SearchMenu::Profiles);
            return true;
        }
        match key {
            Key::Named(NamedKey::ArrowDown) => self.move_selection(1),
            Key::Named(NamedKey::ArrowUp) => self.move_selection(-1),
            Key::Named(NamedKey::ArrowLeft) if self.query.is_empty() => {
                let _ = self.move_pin_horizontal(-1);
                true
            }
            Key::Named(NamedKey::ArrowRight) if self.query.is_empty() => {
                let _ = self.move_pin_horizontal(1);
                true
            }
            Key::Named(NamedKey::PageDown) => self.move_selection(8),
            Key::Named(NamedKey::PageUp) => self.move_selection(-8),
            Key::Named(NamedKey::Enter) => {
                let disposition = if mods.control_key() || mods.super_key() {
                    Disposition::NewWindow
                } else {
                    Disposition::CurrentWindow
                };
                self.request_open(disposition);
                true
            }
            // Tab reaches the line's actions, the surface's only buttons a
            // keyboard has to get to; with no line it changes nothing.
            Key::Named(NamedKey::Tab) if !command_modifier => {
                self.enter_offer(mods.shift_key());
                true
            }
            _ => {
                self.edit_query(key, text, mods);
                true
            }
        }
    }

    pub fn mouse_down(&mut self, x: f32, y: f32, ctrl: bool) -> bool {
        self.pointer = (x, y);
        self.tooltip.clear();
        if self.menu != SearchMenu::None {
            // The calendar first: its rows are cells, not a 32px list, and its
            // own hit test is the only one that knows where a day is drawn.
            if self.temporal.is_some() {
                let shell = self.popover().map(|shell| shell.rect);
                match shell.filter(|rect| rect.contains(x, y)) {
                    Some(rect) => {
                        let now = Instant::now();
                        let outcome = self.temporal.as_mut().expect("just checked").click(
                            &mut self.engine,
                            x - rect.x,
                            y - rect.y,
                            now,
                        );
                        if let due_picker::Picked::Commit(written) = outcome {
                            self.commit_temporal(written);
                        }
                    }
                    // A press outside closes it and writes nothing, the same
                    // dismissal every other popover here has.
                    None => self.close_filter_completion(),
                }
                return true;
            }
            if let Some(row) = self.popover_row_at(x, y) {
                self.activate_popover_row(row);
            } else if self.menu == SearchMenu::Tags {
                // A press outside closes it and writes nothing — the same
                // dismissal every other popover here has, and the same one the
                // editor's tag chooser has.
                self.close_tag_completion();
            } else if self.menu == SearchMenu::Filters {
                self.close_filter_completion();
            } else {
                self.menu = SearchMenu::None;
            }
            return true;
        }
        if self.sort_rect().contains(x, y) {
            self.open_menu(SearchMenu::Sort);
            return true;
        }
        if PROFILE_PICKER
            && matches!(self.scope, SearchScope::Global)
            && self.profiles_chip_rect().contains(x, y)
        {
            self.open_menu(SearchMenu::Profiles);
            return true;
        }
        if self.scope_chip_rect().contains(x, y) {
            // The chip is Ctrl+Space under the pointer: this workspace only,
            // or every workspace, and back. A search that was opened wide has
            // nowhere to narrow to, and the chip is its workspaces filter.
            if !self.toggle_scope() {
                self.open_menu(SearchMenu::Workspaces);
            }
            return true;
        }
        if self.filters_resettable() && self.reset_filters_rect().contains(x, y) {
            self.reset_filters();
            return true;
        }
        let query_rect = self.query_rect();
        if self.query.click(&mut self.engine, query_rect, x, y) {
            return true;
        }
        if let Some(action) = self.offer_action_at(x, y) {
            self.offer.focus = None;
            return self.press_offer(action);
        }
        if self.lifecycle == LifecycleFilter::Live
            && !self.filters.active()
            && self.page.hits.is_empty()
            && !self.query.is_empty()
            && self.empty_page_is_verdict()
            && self
                .profile_workspaces_rect()
                .is_some_and(|rect| rect.contains(x, y))
        {
            self.switch_to_profile_scope();
            return true;
        }
        // The scrollbar is above every row, including compact recent-query
        // rows whose wide hit rectangles reach into its gutter.
        if self.in_scrollbar_gutter(x, y) {
            if let Some(bar) = self.scrollbar() {
                let thumb = self.scrollbar_rect().unwrap();
                let grab = if thumb.contains(x, y) {
                    y - thumb.y
                } else {
                    bar.thumb_height * 0.5
                };
                self.list.scroll = bar.scroll_for_pointer(y, grab);
                self.scroll_drag = Some(grab);
            }
            return true;
        }
        if self.query.is_empty() {
            for index in 0..self.landing_pin_count() {
                if self.pin_chip_rect(index).contains(x, y) {
                    self.selected_pin = Some(index);
                    self.selected_recent_query = None;
                    self.request_open(if ctrl {
                        Disposition::NewWindow
                    } else {
                        Disposition::CurrentWindow
                    });
                    return true;
                }
            }
        }
        if self.query.is_empty() && self.shows_recent_queries() {
            for index in 0..self.recent_query_count() {
                if self.recent_query_rect(index).contains(x, y) {
                    self.activate_recent_query(index);
                    return true;
                }
            }
        }
        if self.lifecycle == LifecycleFilter::Live
            && !self.filters.active()
            && self.page.hits.is_empty()
            && !self.query.is_empty()
            && self.empty_page_is_verdict()
            && self
                .archived_workspaces_rect()
                .is_some_and(|rect| rect.contains(x, y))
        {
            self.search_archived_workspaces();
            return true;
        }
        if self.lifecycle == LifecycleFilter::Live
            && !self.filters.active()
            && self.page.hits.is_empty()
            && !self.query.is_empty()
            && self.empty_page_is_verdict()
            && self.deleted_pages_rect().contains(x, y)
        {
            self.toggle_deleted_pages();
            return true;
        }
        if let Some(row) = self.create_row_at(y)
            && self.create_row_rect(row).contains(x, y)
        {
            self.selected_create = Some(row);
            self.request_open(if ctrl {
                Disposition::NewWindow
            } else {
                Disposition::CurrentWindow
            });
            return true;
        }
        if self.results_rect().contains(x, y)
            && let Some(row) = self.list.row_at(
                self.results_top()
                    + if self.query.is_empty() {
                        self.opened_rows_offset()
                    } else {
                        0.0
                    },
                y,
                self.visible_hit_count(),
            )
        {
            self.list.selected = row;
            self.selected_recent_query = None;
            self.selected_pin = None;
            self.remember_current_selection();
            if !self.query.is_empty() && row.saturating_add(5) >= self.page.hits.len() {
                self.load_more();
            }
            self.request_open(if ctrl {
                Disposition::NewWindow
            } else {
                Disposition::CurrentWindow
            });
            return true;
        }
        false
    }

    pub fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        // A popover is modal to this surface. Its rows do their own hit test;
        // the result list underneath must not react merely because the picker
        // happens to cover it.
        if self.menu != SearchMenu::None {
            if self.menu == SearchMenu::Profiles {
                let next = self.popover_row_at(x, y);
                let changed = next != self.menu_selected;
                self.menu_selected = next;
                return changed | self.hover.take().is_some() | self.tooltip.clear();
            } else if self.temporal.is_some() {
                let rect = self.popover().map(|shell| shell.rect);
                let changed = match (rect, &mut self.temporal) {
                    (Some(rect), Some(picker)) => picker.hover(x - rect.x, y - rect.y),
                    _ => false,
                };
                return changed | self.hover.take().is_some() | self.tooltip.clear();
            }
            let changed = self.hover.take().is_some();
            return changed | self.tooltip.clear();
        }
        let tooltip_changed = self
            .tooltip
            .set_hover(self.tooltip_at(x, y), Instant::now());
        let query_rect = self.query_rect();
        if self.query.drag(&mut self.engine, query_rect, x) {
            return true;
        }
        if let Some(grab) = self.scroll_drag
            && let Some(bar) = self.scrollbar()
        {
            let next = bar.scroll_for_pointer(y, grab);
            let changed = (next - self.list.scroll).abs() > f32::EPSILON;
            self.list.scroll = next;
            return changed || tooltip_changed;
        }
        let next = if self.results_rect().contains(x, y) && !self.in_scrollbar_gutter(x, y) {
            self.list
                .row_at(self.results_top(), y, self.visible_hit_count())
        } else {
            None
        };
        let changed = next != self.hover;
        self.hover = next;
        let next_offer = self.offer_action_at(x, y);
        let offer_changed = next_offer != self.offer.hover;
        self.offer.hover = next_offer;
        let next_create = self
            .create_row_at(y)
            .filter(|row| self.create_row_rect(*row).contains(x, y));
        let create_changed = next_create != self.hover_create;
        self.hover_create = next_create;
        changed || create_changed || tooltip_changed || offer_changed
    }

    pub fn mouse_up(&mut self) -> bool {
        self.query.release();
        self.scroll_drag = None;
        // View's mouse-up boolean tells the shell that customer state changed.
        // Scrolling is local presentation state and must never touch Loro.
        false
    }

    pub fn mouse_double_click(&mut self, x: f32, y: f32) -> bool {
        // **The second press of a double click is not a second answer.** The
        // first one names a day and raises the step *under the pointer*, so
        // replaying it would commit whichever side happened to be drawn there.
        if self.temporal.is_some() {
            return true;
        }
        if self.menu != SearchMenu::None {
            return self.mouse_down(x, y, false);
        }
        let query_rect = self.query_rect();
        if self.query.double_click(&mut self.engine, query_rect, x, y) {
            return true;
        }
        self.request_open(Disposition::CurrentWindow);
        true
    }

    pub fn scroll_by(&mut self, delta: MouseScrollDelta) {
        let amount = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * self.list.row_height * 0.7,
            MouseScrollDelta::PixelDelta(pos) => -pos.y as f32,
        };
        if self.menu != SearchMenu::None {
            // A calendar is a fixed panel: there is nothing under it to reach.
            if self.temporal.is_some() {
                return;
            }
            if let Some(shell) = self.popover() {
                let content = if self.menu == SearchMenu::Profiles {
                    profile_picker::content_height(self.menu_row_count())
                } else {
                    12.0 + self.menu_row_count() as f32 * 32.0
                };
                self.menu_scroll =
                    (self.menu_scroll + amount).clamp(0.0, (content - shell.rect.h).max(0.0));
            }
            return;
        }
        let content_height = self.scroll_content_height();
        self.list
            .scroll_by_content(amount, content_height, self.results_height());
        if self.query.is_empty() {
            return;
        }
        let visible_bottom = self.list.scroll + self.results_height();
        if visible_bottom + self.list.row_height * 5.0
            >= self.page.hits.len() as f32 * self.list.row_height
        {
            self.load_more();
        }
    }

    pub fn cursor_icon(&self) -> CursorIcon {
        let deleted = self.lifecycle == LifecycleFilter::Live
            && !self.filters.active()
            && self.page.hits.is_empty()
            && !self.query.is_empty()
            && self.empty_page_is_verdict()
            && self
                .deleted_pages_rect()
                .contains(self.pointer.0, self.pointer.1);
        let profile_workspaces = self.lifecycle == LifecycleFilter::Live
            && !self.filters.active()
            && self.page.hits.is_empty()
            && !self.query.is_empty()
            && self.empty_page_is_verdict()
            && self
                .profile_workspaces_rect()
                .is_some_and(|rect| rect.contains(self.pointer.0, self.pointer.1));
        let control = self.sort_rect().contains(self.pointer.0, self.pointer.1)
            || (PROFILE_PICKER
                && matches!(self.scope, SearchScope::Global)
                && self
                    .profiles_chip_rect()
                    .contains(self.pointer.0, self.pointer.1))
            || self
                .scope_chip_rect()
                .contains(self.pointer.0, self.pointer.1)
            || (self.filters_resettable()
                && self
                    .reset_filters_rect()
                    .contains(self.pointer.0, self.pointer.1))
            || self
                .popover()
                .is_some_and(|popover| popover.contains(self.pointer.0, self.pointer.1))
            || self
                .recent_queries
                .iter()
                .take(RECENT_QUERY_LIMIT)
                .enumerate()
                .any(|(index, _)| {
                    self.query.is_empty()
                        && self.shows_recent_queries()
                        && self
                            .recent_query_rect(index)
                            .contains(self.pointer.0, self.pointer.1)
                });
        // Whole hit lane (wider than the drawn pill), and while a drag is held
        // even if the pointer leaves it.
        if self.scroll_drag.is_some() || self.in_scrollbar_gutter(self.pointer.0, self.pointer.1) {
            CursorIcon::NsResize
        } else if (self.hover.is_some() && !self.replacing_results())
            || self.offer.hover.is_some()
            || deleted
            || profile_workspaces
            || control
        {
            koru_ui::cursor::PRESS
        } else if self.query_rect().contains(self.pointer.0, self.pointer.1) {
            CursorIcon::Text
        } else {
            CursorIcon::Default
        }
    }
}
