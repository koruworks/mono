// SPDX-License-Identifier: MPL-2.0

//! The person's own apps, in this window.
//!
//! Apps belong to the profile and are folders on this computer
//! (`koru-apps`). This is where a window comes to know them: which profile's
//! it shows, what apps there are, and everything a person can do to one from
//! the Apps view of the sidebar and from the Apps page: open it, make one,
//! rename, duplicate and delete.
//!
//! **Nothing here reads or writes the disk on the window's thread.** The
//! work is asked of the [`Desk`](crate::apps::desk::Desk), which wakes the
//! window when it is done; [`MainView::maintain_apps`] takes what came of it.
//! The list is read again when the window comes to the front and when the
//! Apps view is opened, so an app made in another window is there the next
//! time anybody looks.

use std::path::PathBuf;
use std::time::Instant;

use koru_core::ProfileId;
use koru_i18n::{Key, t};

use super::context_menu::AppVerb;
use super::new_document::Purpose as PromptPurpose;
use super::{MainView, MenuAction, MenuSubject, NewDocument, Tab, TabView, ToastPayload};
use crate::apps::desk::{Desk, Done, Work};
use crate::apps::home::{self, Press};
use crate::apps::starters::{BLANK, Starter};
use crate::apps::{AppId, AppStore, Listed, Shelf, StoreError};
use crate::frond_view::Kind;
use crate::panes::explore::NavigatorMode;
use crate::panes::explore::app_list::{AppRow, Ask, RowState};

/// What a tab put back from the last session is called until the apps have
/// been read: nothing that could be taken for a name.
const UNNAMED: &str = "…";

/// Opens the apps of a profile: a folder of this computer, or of a disk held
/// in memory in a test.
type Stores = Box<dyn Fn(ProfileId) -> AppStore + Send + Sync>;

/// Starts the process that shows an app in a window of its own, from the
/// arguments of that process. A test keeps the arguments and starts nothing.
type Launcher = Box<dyn Fn(&[String]) -> std::io::Result<()>>;

/// A window only starts another program for a person who asked it to, and
/// a test is nobody: until it says what a launch is, there is none.
fn launcher() -> Launcher {
    if cfg!(test) {
        Box::new(|_| Err(std::io::Error::other("a test starts no program")))
    } else {
        Box::new(koru_workspace_host::startup::launch_with)
    }
}

/// The channel root this Koru was started on, which a window it starts
/// must be told: without it the new process looks in the default store.
fn channel_root() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let root = koru_workspace_host::cli::root_from_args()?;
    Some(std::path::absolute(&root).unwrap_or(root))
}

pub(super) struct Apps {
    /// How a profile's apps are opened. `None` until the window is told
    /// where they are kept, and then it shows none.
    stores: Option<Stores>,
    /// Whose apps the shelf holds.
    profile: Option<ProfileId>,
    shelf: Shelf,
    desk: Desk,
    listed: Vec<Listed>,
    /// Whether `listed` is what the disk said, rather than nothing yet.
    loaded: bool,
    /// The app a new name is being asked for, and the revision it had when
    /// the person asked.
    renaming: Option<(AppId, u64)>,
    /// Apps this window asked to be made, to open when they are.
    opening: Vec<AppId>,
    launcher: Launcher,
    /// The app the side panel's chat is over, whole: what a message sent
    /// there gives its agent to change (`app_calls.rs`). Read by the desk
    /// and kept here, so a message is never held up by the disk.
    pub(super) chat_app: Option<(AppId, std::sync::Arc<koru_ai_core::app_calls::AppState>)>,
    /// The app and revision the desk was last asked to read for that.
    pub(super) chat_app_asked: Option<(AppId, u64)>,
    /// Changes a chat sent that were tried and answered away from the
    /// window, for the window to take.
    pub(super) reviews: std::sync::Arc<std::sync::Mutex<Vec<crate::apps::review::Ended>>>,
    /// How that work says it is done.
    pub(super) wake: crate::frond_view::Wake,
    /// Do that work where the caller stands: a test, over a disk that is
    /// only memory.
    pub(super) inline: bool,
}

impl Apps {
    pub(super) fn new() -> Self {
        let shelf = Shelf::default();
        Self {
            stores: None,
            profile: None,
            desk: Desk::new(shelf.clone(), std::sync::Arc::new(|| {})),
            shelf,
            listed: Vec::new(),
            loaded: false,
            renaming: None,
            opening: Vec::new(),
            launcher: launcher(),
            chat_app: None,
            chat_app_asked: None,
            reviews: std::sync::Arc::default(),
            wake: std::sync::Arc::new(|| {}),
            inline: false,
        }
    }

    pub(super) fn store(&self) -> Option<AppStore> {
        self.shelf.store()
    }

    /// Have the desk read one app whole. What it read comes back as
    /// [`Done::Files`].
    pub(super) fn read_whole(&mut self, id: AppId) {
        self.desk.ask(Work::Files { id });
    }

    pub(super) fn entry(&self, id: &AppId) -> Option<&crate::apps::Entry> {
        self.listed.iter().find_map(|listed| match listed {
            Listed::App(entry) if entry.id == *id => Some(entry),
            _ => None,
        })
    }
}

/// One folder of the profile's apps, as the sidebar lists it.
fn row(listed: &Listed) -> AppRow {
    let id = listed.id().clone();
    let number = crate::apps::number(&id);
    match listed {
        Listed::App(entry) => AppRow {
            id,
            number,
            name: entry.record.name.clone(),
            glyph: crate::apps::glyph(&entry.record.icon),
            color: crate::apps::rgb(&entry.record.color),
            state: RowState::Ready,
            revision: entry.record.revision,
        },
        Listed::Newer { name, .. } => AppRow {
            id,
            number,
            name: name.clone().unwrap_or_default(),
            glyph: koru_draw::icons::CUBE,
            color: None,
            state: RowState::Newer,
            revision: 0,
        },
        Listed::Broken { .. } => AppRow {
            id,
            number,
            name: String::new(),
            glyph: koru_draw::icons::WARNING,
            color: None,
            state: RowState::Broken,
            revision: 0,
        },
    }
}

impl MainView {
    // ---------------------------------------------------------- whose apps

    /// Where every profile's apps are kept on this computer.
    pub(crate) fn set_apps_root(&mut self, root: PathBuf) {
        self.apps.stores = Some(Box::new(move |profile| {
            crate::apps::store_at(&root, profile)
        }));
        self.apps.profile = None;
    }

    /// Keep every profile's apps on `disk`, which is only memory, and do
    /// the work where the test stands rather than on a thread of its own.
    #[cfg(test)]
    pub(crate) fn set_apps_disk_for_test(&mut self, disk: koru_apps::MemoryDisk) {
        self.apps.desk = Desk::inline(self.apps.shelf.clone());
        self.apps.inline = true;
        self.apps.stores = Some(Box::new(move |profile| tests::store(&disk, profile)));
        self.apps.profile = None;
    }

    /// Keep what a launch would have started, and start nothing.
    #[cfg(test)]
    pub(crate) fn set_app_launcher_for_test(
        &mut self,
        launcher: impl Fn(&[String]) -> std::io::Result<()> + 'static,
    ) {
        self.apps.launcher = Box::new(launcher);
    }

    // ------------------------------------------------ a window of its own

    /// The app tab `i` shows, where it is one of the person's own that can
    /// be moved to a window of its own: this window knows whose it is and
    /// which workspace it would be for.
    fn popping_app(&self, i: usize) -> Option<crate::apps::window::Launch> {
        let TabView::App(pane) = &self.tabs().get(i)?.view else {
            return None;
        };
        let Kind::Saved(app) = pane.kind() else {
            return None;
        };
        Some(crate::apps::window::Launch {
            app: app.clone(),
            profile: self.apps.profile?,
            workspace: Some(self.current_workspace()?),
            root: channel_root(),
        })
    }

    /// Whether *Move to new window* is offered on tab `i` as an app's.
    pub(super) fn app_pops_out(&self, i: usize) -> bool {
        self.popping_app(i).is_some()
    }

    /// **Move an app to a window of its own**: a process of its own, for
    /// the workspace this window is on now, and the tab closes.
    ///
    /// The tab closes only once the other program was started. Where it
    /// could not be, the app stays where it is and the person is told.
    pub(super) fn pop_out_app(&mut self, i: usize) -> bool {
        let Some(launch) = self.popping_app(i) else {
            return false;
        };
        match (self.apps.launcher)(&launch.args()) {
            Ok(()) => {
                tracing::info!(
                    target: "koru::apps",
                    app = %launch.app,
                    reason_code = "moved_to_window",
                    "an app was moved to a window of its own"
                );
                self.close(i);
                true
            }
            Err(error) => {
                tracing::warn!(
                    target: "koru::apps",
                    reason_code = "window_failed",
                    error = %error,
                    "an app's own window could not be started"
                );
                self.apps_notice(Key::AppsCouldNotOpenWindow)
            }
        }
    }

    /// How the desk says it has finished something.
    pub(super) fn set_apps_wake(&mut self, wake: crate::frond_view::Wake) {
        self.apps.desk.set_wake(wake.clone());
        self.apps.wake = wake;
    }

    /// **Show the apps of the profile the window shows now.** A different
    /// profile's apps are a different folder: what was listed is forgotten
    /// and the new folder is read.
    fn sync_apps_profile(&mut self) -> bool {
        let profile = self
            .pane_context
            .as_ref()
            .map(|(_, profile, _, _)| *profile);
        let Some(stores) = &self.apps.stores else {
            return false;
        };
        if self.apps.profile == profile {
            return false;
        }
        self.apps.profile = profile;
        self.apps.shelf.put(profile.map(stores));
        self.apps.listed.clear();
        self.apps.loaded = false;
        self.apps.renaming = None;
        self.apps.opening.clear();
        self.apps.chat_app = None;
        self.apps.chat_app_asked = None;
        let forgot = self.explore.apps_mut().forget();
        self.refresh_apps();
        forgot
    }

    /// Read what apps there are, again.
    pub(super) fn refresh_apps(&mut self) {
        // No profile's apps to read: nothing is asked, and no thread started.
        if koru_features::frond() && self.apps.shelf.store().is_some() {
            self.apps.desk.ask(Work::List);
        }
    }

    // ------------------------------------------------------------ each pass

    /// Take what the desk finished and do what was asked in the Apps view
    /// and on the Apps page since the last pass.
    pub(super) fn maintain_apps(&mut self) -> bool {
        if !koru_features::frond() {
            return false;
        }
        let mut changed = self.sync_apps_profile();
        for done in self.apps.desk.take() {
            changed |= self.apps_done(done);
        }
        for ask in self.explore.apps_mut().take_asks() {
            changed |= match ask {
                Ask::Open(id) => self.open_app(&id),
                Ask::New => self.new_app(&BLANK),
                Ask::Menu { id, at } => self.open_app_menu(&id, at),
                Ask::Rename(id) => self.ask_app_name(&id),
                Ask::Delete(id) => self.delete_app(&id),
            };
        }
        let mut pressed = Vec::new();
        self.each_app_mut(|_, pane| {
            pressed.extend(pane.take_presses());
            false
        });
        for press in pressed.iter().filter_map(|id| Press::parse(id)) {
            changed |= match press {
                Press::New => self.new_app(&BLANK),
                Press::Starter(starter) => self.new_app(starter),
            };
        }
        // Which app is in front, for the row the list shows as chosen.
        let front = match &self.tabs().active_tab().view {
            TabView::App(pane) => match pane.kind() {
                Kind::Saved(id) => Some(id.clone()),
                _ => None,
            },
            _ => None,
        };
        changed |= self.explore.apps_mut().set_open(front);
        changed
    }

    fn apps_done(&mut self, done: Done) -> bool {
        match done {
            Done::Listed(listed) => self.apps_listed(listed),
            Done::Created(Ok(entry)) | Done::Duplicated(Ok(entry)) => {
                let Some(at) = self.apps.opening.iter().position(|id| *id == entry.id) else {
                    return false;
                };
                self.apps.opening.remove(at);
                self.open_app(&entry.id)
            }
            // A picture is asked for by an app's own window, never by this.
            Done::Renamed(Ok(_)) | Done::Deleted(_, Ok(())) | Done::Icon(_) => false,
            Done::Files(id, state) => {
                // Only the newest asked for: the chat may be over another
                // app by now.
                if self.apps.chat_app_asked.as_ref().map(|(asked, _)| asked) == Some(&id) {
                    self.apps.chat_app = state.map(|state| (id, std::sync::Arc::new(state)));
                }
                false
            }
            Done::Renamed(Err(StoreError::Stale { .. })) => {
                self.apps_notice(Key::AppsChangedElsewhere)
            }
            Done::Created(Err(error))
            | Done::Duplicated(Err(error))
            | Done::Renamed(Err(error)) => {
                // Not the path: it can hold a person's name.
                tracing::warn!(
                    target: "koru::apps",
                    reason_code = "save_failed",
                    error = %error,
                    "an app could not be saved"
                );
                self.apps_notice(Key::AppsCouldNotSave)
            }
            Done::Deleted(_, Err(error)) => {
                tracing::warn!(
                    target: "koru::apps",
                    reason_code = "delete_failed",
                    error = %error,
                    "an app could not be moved to the recycle bin"
                );
                self.apps_notice(Key::AppsCouldNotDelete)
            }
        }
    }

    pub(super) fn apps_notice(&mut self, words: Key) -> bool {
        self.toast = Some((
            koru_ui::Toast::new(
                t(crate::format::lang(), words).to_owned(),
                None,
                Instant::now(),
            ),
            ToastPayload::None,
        ));
        true
    }

    /// The apps there are now. The sidebar lists them, and every tab over
    /// one is told what it is called and whether it is still there.
    fn apps_listed(&mut self, listed: Vec<Listed>) -> bool {
        let mut changed = self
            .explore
            .apps_mut()
            .set_rows(listed.iter().map(row).collect());
        self.apps.listed = listed;
        self.apps.loaded = true;
        let lang = crate::format::lang();
        let apps = &self.apps;
        let mut renamed = false;
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                let TabView::App(pane) = &mut tab.view else {
                    continue;
                };
                let Kind::Saved(id) = pane.kind().clone() else {
                    continue;
                };
                match apps.listed.iter().find(|listed| *listed.id() == id) {
                    Some(Listed::App(entry)) => {
                        pane.set_mark(crate::apps::glyph(&entry.record.icon));
                        // Brought back from the Recycle Bin.
                        pane.came_back();
                        if pane.rename(&entry.record.name) || tab.label != entry.record.name {
                            tab.set_name(&entry.record.name);
                            renamed = true;
                        }
                    }
                    // There, and not something this Koru can run. The tab
                    // says which, as its row in the list does; the pane says
                    // why when it tries to read it.
                    Some(other) => {
                        if tab.label == UNNAMED {
                            let words = row(other).label(lang);
                            pane.rename(&words);
                            tab.set_name(&words);
                            renamed = true;
                        }
                    }
                    // Not there: in the Recycle Bin, or deleted for good. The
                    // tab stays and says so now, rather than when the script
                    // next looks for its files. A tab put back for an app
                    // that is not there was never given a name; one whose
                    // app was deleted since keeps the name it had.
                    None => {
                        let words = t(lang, Key::AppsDeleted);
                        let unnamed = tab.label == UNNAMED;
                        if unnamed {
                            pane.rename(words);
                        }
                        changed |= pane.went();
                        if unnamed {
                            tab.set_name(words);
                            renamed = true;
                        }
                    }
                }
            }
        }
        if renamed {
            self.mark_tab_widths_stale();
            changed = true;
        }
        changed
    }

    // ------------------------------------------------------------- opening

    /// Where the tab over `wanted` is, if one is open.
    pub(super) fn app_tab_where(
        &self,
        wanted: impl Fn(&Kind) -> bool,
    ) -> Option<(super::panes::PanePath, usize)> {
        self.panes.iter_groups().find_map(|(path, group)| {
            group
                .tabs()
                .iter()
                .position(|tab| matches!(&tab.view, TabView::App(pane) if wanted(pane.kind())))
                .map(|index| (path, index))
        })
    }

    /// Bring the tab at `at` to the front, or open `tab` in front.
    fn show_app_tab(
        &mut self,
        at: Option<(super::panes::PanePath, usize)>,
        tab: impl FnOnce(&mut Self) -> Tab,
    ) -> bool {
        if let Some((path, index)) = at {
            self.panes.set_focus(path);
            let _ = self.select(index);
            return true;
        }
        let mut tab = tab(self);
        tab.home = self.current_workspace();
        self.record_jump();
        self.tabs_mut().push(tab);
        self.slides_mut().clear();
        self.mark_tab_widths_stale();
        self.size_visible_groups();
        self.ensure_tab_visible(self.tabs().active());
        true
    }

    /// Open one of the person's apps: the tab already over it, or a new one.
    pub(super) fn open_app(&mut self, id: &AppId) -> bool {
        let Some(entry) = self.apps.entry(id).cloned() else {
            return false;
        };
        let at = self.app_tab_where(|kind| *kind == Kind::Saved(id.clone()));
        self.show_app_tab(at, |view| view.app_tab(&entry.id, &entry.record.name))
    }

    /// A tab over the app `id`, called `name` until the apps are read.
    fn app_tab(&mut self, id: &AppId, name: &str) -> Tab {
        let frond = crate::apps::frond(&self.apps.shelf, id, name);
        let mut tab = Tab::app(frond, self.app_wake.clone());
        if let (Some(entry), TabView::App(pane)) = (self.apps.entry(id), &mut tab.view) {
            pane.set_mark(crate::apps::glyph(&entry.record.icon));
        }
        tab
    }

    /// The Apps page: the tab already showing it, or a new one.
    pub(super) fn open_apps_page(&mut self) -> bool {
        if !koru_features::frond() {
            return false;
        }
        let at = self.app_tab_where(|kind| *kind == Kind::Page);
        self.show_app_tab(at, |view| view.apps_page_tab())
    }

    fn apps_page_tab(&mut self) -> Tab {
        let mut tab = Tab::app(home::frond(crate::format::lang()), self.app_wake.clone());
        if let TabView::App(pane) = &mut tab.view {
            pane.set_mark(crate::panes::explore::ExploreView::navigator_mode_icon(
                NavigatorMode::Apps,
            ));
        }
        tab
    }

    /// **The Apps view was chosen.** Its page comes to the front beside the
    /// list, unless an app is what the person is looking at: choosing the
    /// view to see the list must not take the app away.
    pub(super) fn show_apps_view(&mut self) -> bool {
        self.refresh_apps();
        if matches!(self.tabs().active_tab().view, TabView::App(_)) {
            return true;
        }
        self.open_apps_page()
    }

    // ------------------------------------------------------ the last session

    /// The tab a saved `app:<id>` comes back as. An id that could not be an
    /// app's gives nothing; an app that is gone gives a tab that says so.
    pub(super) fn restored_app_tab(&mut self, id: &str) -> Option<Tab> {
        if !koru_features::frond() {
            return None;
        }
        let id = AppId::parse(id)?;
        let name = self
            .apps
            .entry(&id)
            .map_or(UNNAMED.to_owned(), |entry| entry.record.name.clone());
        Some(self.app_tab(&id, &name))
    }

    /// The tab a saved `apps` comes back as.
    pub(super) fn restored_apps_page(&mut self) -> Option<Tab> {
        koru_features::frond().then(|| self.apps_page_tab())
    }

    /// What a tab over an app is saved as: the app's id, or the Apps page.
    /// A folder a developer named is not kept.
    pub(super) fn saved_app_ref(kind: &Kind) -> Option<koru_workspace_host::TabRef> {
        match kind {
            Kind::Saved(id) => Some(koru_workspace_host::TabRef::App(id.to_string())),
            Kind::Page => Some(koru_workspace_host::TabRef::Apps),
            Kind::Folder => None,
        }
    }

    // -------------------------------------------------------------- making

    /// Make a new app from `starter` and open it.
    pub(super) fn new_app(&mut self, starter: &'static Starter) -> bool {
        if !koru_features::frond() || self.apps.shelf.store().is_none() {
            return false;
        }
        let id = crate::apps::fresh_id();
        self.apps.opening.push(id.clone());
        self.apps.desk.ask(Work::Create {
            id,
            draft: starter.draft(crate::format::lang()),
        });
        true
    }

    /// Make a copy of an app, called *{name} copy*, and open it.
    pub(super) fn duplicate_app(&mut self, id: &AppId) -> bool {
        let Some(entry) = self.apps.entry(id) else {
            return false;
        };
        let name = koru_i18n::fill(
            t(crate::format::lang(), Key::AppsCopyName),
            &[&entry.record.name],
        );
        let to = crate::apps::fresh_id();
        self.apps.opening.push(to.clone());
        self.apps.desk.ask(Work::Duplicate {
            from: id.clone(),
            to,
            name,
        });
        true
    }

    /// Whether this computer has somewhere a deleted app can be brought
    /// back from. Where it has not, deleting is not offered.
    pub(super) fn can_delete_apps() -> bool {
        koru_recycle::AVAILABLE
    }

    /// Move an app to the Recycle Bin. Its tabs say so, and stay.
    ///
    /// Not refused here where there is no Recycle Bin: the store refuses,
    /// nothing is deleted, and the person is told so.
    pub(super) fn delete_app(&mut self, id: &AppId) -> bool {
        if !self.apps.listed.iter().any(|listed| listed.id() == id) {
            return false;
        }
        self.apps.desk.ask(Work::Delete { id: id.clone() });
        true
    }

    // ------------------------------------------------------------ renaming

    /// Ask what an app is to be called, in the window's name prompt.
    pub(super) fn ask_app_name(&mut self, id: &AppId) -> bool {
        if self.new_document.is_some() {
            return false;
        }
        let Some(entry) = self.apps.entry(id) else {
            return false;
        };
        let (revision, name) = (entry.record.revision, entry.record.name.clone());
        self.apps.renaming = Some((id.clone(), revision));
        self.new_document = Some(NewDocument::with_purpose(
            &mut self.engine,
            PromptPurpose::RenameApp,
            &name,
        ));
        true
    }

    /// The name prompt was answered.
    pub(super) fn rename_app(&mut self, name: &str) -> bool {
        let Some((id, base)) = self.apps.renaming.take() else {
            return false;
        };
        let name = name.trim();
        if name.is_empty() || self.apps.entry(&id).is_some_and(|e| e.record.name == name) {
            return false;
        }
        self.apps.desk.ask(Work::Rename {
            id,
            base,
            name: name.to_owned(),
        });
        true
    }

    // ------------------------------------------------------------ the menu

    /// A row's menu: what can be done to that app.
    fn open_app_menu(&mut self, id: &AppId, at: (f32, f32)) -> bool {
        let Some(app) = self.explore.apps().row(id) else {
            return false;
        };
        let mut items = Vec::new();
        if app.state == RowState::Ready {
            items.extend([
                MenuAction::App(AppVerb::Open),
                MenuAction::App(AppVerb::Rename),
                MenuAction::App(AppVerb::Duplicate),
            ]);
        }
        if Self::can_delete_apps() {
            if !items.is_empty() {
                items.push(MenuAction::Divider);
            }
            items.push(MenuAction::App(AppVerb::Delete));
        }
        if items.is_empty() {
            return false;
        }
        // The list is at the window's left edge, so the menu hangs to the
        // right of where it was asked for.
        self.open_subject_menu_hung(
            MenuSubject::App { id: id.clone() },
            items,
            at,
            super::MenuAnchor::Cursor,
        )
    }

    /// Do what was chosen from an app's menu.
    pub(super) fn choose_app_action(&mut self, id: &AppId, verb: AppVerb) -> bool {
        match verb {
            AppVerb::Open => self.open_app(id),
            AppVerb::Rename => self.ask_app_name(id),
            AppVerb::Duplicate => self.duplicate_app(id),
            AppVerb::Delete => self.delete_app(id),
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
