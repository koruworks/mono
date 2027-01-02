// SPDX-License-Identifier: MPL-2.0

//! An app in a window of its own.
//!
//! **A process of its own**, started with the app and a workspace. So it
//! does not follow Koru from one workspace to the next, it stays open when
//! Koru closes, and it cannot slow Koru down. What is here is everything
//! about such a window that is not the app: the line that starts it, what
//! the taskbar is told about it, the picture the taskbar shows, and the rule
//! that one app has one window for one workspace.

use std::path::{Path, PathBuf};

use koru_core::profile::WorkspaceEntry;
use koru_core::{ProfileId, WorkspaceId};
use koru_draw::text::TextEngine;

use super::desk::{Desk, Done, Work};
use super::{AppId, Entry, Listed, Shelf};
use crate::frond_view::Wake;

/// What starts an app's own window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Launch {
    pub app: AppId,
    pub profile: ProfileId,
    /// The workspace the window is for. `None` is the taskbar's pin, which
    /// opens the one the app was last used with.
    pub workspace: Option<WorkspaceId>,
    /// The channel root of the Koru that started it. Without it the new
    /// process would look for the app in the default store.
    pub root: Option<PathBuf>,
}

impl Launch {
    /// The arguments of the process that shows it.
    pub(crate) fn args(&self) -> Vec<String> {
        let mut out = vec![
            "--app".to_owned(),
            self.app.to_string(),
            "--store-profile".to_owned(),
            self.profile.to_storage(),
        ];
        if let Some(workspace) = self.workspace {
            out.extend(["--workspace".to_owned(), workspace.to_storage()]);
        }
        if let Some(root) = &self.root {
            out.extend(["--root".to_owned(), root.display().to_string()]);
        }
        out
    }

    /// The line the taskbar keeps for the app's pin: what runs when the pin
    /// is clicked and no window of the app is open.
    ///
    /// **No workspace on it.** One app has one pin whatever workspaces it is
    /// open for, so the pin cannot name one; the app's folder remembers
    /// which was used last.
    pub(crate) fn pin_command(&self, exe: &Path) -> String {
        let mut line = format!(
            "\"{}\" --app {} --store-profile {}",
            exe.display(),
            self.app,
            self.profile.to_storage()
        );
        if let Some(root) = &self.root {
            // A backslash before the closing quote would take the quote
            // with it, so each one at the end is written twice.
            let root = root.to_string_lossy();
            let trailing = root.len() - root.trim_end_matches('\\').len();
            line.push_str(&format!(" --root \"{root}{}\"", "\\".repeat(trailing)));
        }
        line
    }

    /// The name Windows groups the app's windows under. One for the app,
    /// whatever the workspace: the same app open for two workspaces is two
    /// windows under one button. Another build, another root or another
    /// profile is another name, as their apps are other apps.
    pub(crate) fn identity(&self, segment: &str, branch: Option<&str>) -> String {
        let mut hash = blake3::Hasher::new();
        hash.update(branch.unwrap_or_default().as_bytes());
        hash.update(&[0]);
        if let Some(root) = &self.root {
            hash.update(root.as_os_str().as_encoded_bytes());
        }
        hash.update(&[0]);
        hash.update(self.profile.to_storage().as_bytes());
        hash.update(&[0]);
        hash.update(self.app.as_str().as_bytes());
        format!("Koru.App.{segment}.{}", &hash.finalize().to_hex()[..24])
    }

    /// What tells this app's window for `workspace` from every other window
    /// on the computer.
    pub(crate) fn claim(&self, workspace: WorkspaceId) -> String {
        let mut hash = blake3::Hasher::new();
        hash.update(self.identity("", None).as_bytes());
        hash.update(&[0]);
        hash.update(workspace.to_storage().as_bytes());
        format!("Koru.AppWindow.{}", &hash.finalize().to_hex()[..32])
    }
}

/// What the taskbar and the window switcher call the window.
pub(crate) fn title(app: &str, workspace: Option<&str>) -> String {
    match workspace {
        Some(workspace) => format!("{app} — {workspace}"),
        None => app.to_owned(),
    }
}

// ------------------------------------------------------------ the picture

/// What a picture shows, as the name of its file. Another icon or another
/// color is another name, so Windows never shows the one before from its
/// own memory of the path.
pub(crate) fn look(icon: &str, color: &str) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(icon.as_bytes());
    hash.update(&[0]);
    hash.update(color.to_ascii_lowercase().as_bytes());
    hash.finalize().to_hex()[..12].to_string()
}

/// The side of the picture everything smaller is made from.
pub(crate) const MASTER: u32 = 256;

/// What an app with no color of its own stands on.
const PLAIN: (u8, u8, u8) = (0x5B, 0x64, 0x72);

/// Draw the app's mark on its color, `MASTER` wide: the taskbar's picture.
pub(crate) fn picture(
    scene: &mut vello::Scene,
    engine: &mut TextEngine,
    glyph: char,
    color: Option<(u8, u8, u8)>,
) {
    let side = MASTER as f32;
    let (red, green, blue) = color.unwrap_or(PLAIN);
    let root = vello::kurbo::Affine::IDENTITY;
    koru_draw::scene::fill(
        scene,
        root,
        vello::peniko::Color::from_rgb8(red, green, blue),
        &koru_draw::scene::rrect(0.0, 0.0, side, side, side * 0.22),
    );
    let layout = engine.icon_layout(glyph, side * 0.56);
    koru_draw::scene::draw_layout(
        scene,
        root,
        &layout,
        (side - layout.width()) * 0.5,
        (side - layout.height()) * 0.5,
        Some(super::on_color(red, green, blue)),
    );
}

/// The sizes Windows asks an icon file for, small to large.
const SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];

/// An `.ico` file made from one square picture: each size as a PNG, which
/// is what Windows has read in an icon since Vista.
pub(crate) fn ico(master: &image::RgbaImage) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let mut pictures = Vec::with_capacity(SIZES.len());
    for side in SIZES {
        let pixels = koru_draw::brand::resample_icon(master, side);
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(pixels.as_raw(), side, side, image::ExtendedColorType::Rgba8)
            .ok()?;
        pictures.push((side, png));
    }
    let mut out = Vec::new();
    // Reserved, the kind (1 is an icon), and how many pictures follow.
    out.extend(0u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend((pictures.len() as u16).to_le_bytes());
    let mut at = 6 + 16 * pictures.len();
    for (side, png) in &pictures {
        // One byte each, where 0 stands for 256.
        let edge = if *side >= 256 { 0 } else { *side as u8 };
        out.extend([edge, edge, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((png.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += png.len();
    }
    for (_, png) in pictures {
        out.extend(png);
    }
    Some(out)
}

// ------------------------------------------------- one window, one workspace

/// **One app has one window for one workspace.** The first process to ask
/// holds the claim for as long as it runs; one that asks after it brings
/// that window forward and ends.
pub(crate) mod single {
    /// Take the claim named `key`. `false` when another process holds it.
    /// Never given back: it goes when the process does.
    #[cfg(windows)]
    pub(crate) fn claim(key: &str) -> bool {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::HSTRING;
        // SAFETY: a named mutex with default security; the handle is kept
        // until the process ends, which is what holds the claim.
        match unsafe { CreateMutexW(None, false, &HSTRING::from(key)) } {
            Ok(_held) => {
                let said = unsafe { GetLastError() };
                said != ERROR_ALREADY_EXISTS
            }
            // Not being able to ask is not a reason to open nothing.
            Err(_) => true,
        }
    }

    /// Say on the window that it is the one `key` names.
    #[cfg(windows)]
    pub(crate) fn mark(window: &winit::window::Window, key: &str) {
        use windows::Win32::Foundation::{HANDLE, HWND};
        use windows::Win32::UI::WindowsAndMessaging::SetPropW;
        use windows::core::HSTRING;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        // SAFETY: winit owns this live HWND on the current thread. The
        // value only has to be something other than nothing.
        unsafe {
            let _ = SetPropW(
                HWND(handle.hwnd.get() as _),
                &HSTRING::from(key),
                Some(HANDLE(1 as _)),
            );
        }
    }

    /// Bring the window `key` names to the front, restoring it if it was
    /// minimized. `false` when there is no such window.
    #[cfg(windows)]
    pub(crate) fn bring_forward(key: &str) -> bool {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            EnumWindows, GetPropW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
        };
        use windows::core::{BOOL, HSTRING, PCWSTR};

        struct Search {
            key: HSTRING,
            found: HWND,
        }
        unsafe extern "system" fn visit(window: HWND, state: LPARAM) -> BOOL {
            // SAFETY: `state` is the `Search` below, alive for the whole of
            // `EnumWindows`, which calls this on the same thread.
            let search = unsafe { &mut *(state.0 as *mut Search) };
            let marked = unsafe { GetPropW(window, PCWSTR(search.key.as_ptr())) };
            if marked.0.is_null() {
                return BOOL(1);
            }
            search.found = window;
            BOOL(0)
        }
        let mut search = Search {
            key: HSTRING::from(key),
            found: HWND(std::ptr::null_mut()),
        };
        // An error here is how `EnumWindows` reports that `visit` stopped it.
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&mut search as *mut Search as isize)) };
        if search.found.0.is_null() {
            return false;
        }
        unsafe {
            if IsIconic(search.found).as_bool() {
                let _ = ShowWindowAsync(search.found, SW_RESTORE);
            }
            let _ = SetForegroundWindow(search.found);
        }
        true
    }

    #[cfg(not(windows))]
    pub(crate) fn claim(_key: &str) -> bool {
        true
    }

    #[cfg(not(windows))]
    pub(crate) fn mark(_window: &winit::window::Window, _key: &str) {}

    #[cfg(not(windows))]
    pub(crate) fn bring_forward(_key: &str) -> bool {
        false
    }
}

// --------------------------------------------------------- the window's own

/// What the window heard about its app since it last asked.
#[derive(Debug, PartialEq)]
pub(crate) enum News {
    /// The app as its record has it now.
    Is(Entry),
    /// Its folder is not there: it was deleted.
    Gone,
}

/// What an app's own window keeps that is not the app: which workspace it is
/// for, what stands in its frame, and what the taskbar was told.
pub(crate) struct AppFrame {
    launch: Launch,
    desk: Desk,
    /// The workspace the process opened. Not the one it was started for
    /// when that one is not the profile's any more.
    opened: Option<WorkspaceId>,
    workspace: Option<String>,
    icon: String,
    color: String,
    /// The workspace already kept as the one the pin opens.
    kept: Option<WorkspaceId>,
    #[cfg(windows)]
    taskbar: taskbar::Taskbar,
}

impl AppFrame {
    /// `entry` is the app's record as the process read it when it started,
    /// where it could.
    pub(crate) fn new(launch: Launch, shelf: Shelf, wake: Wake, entry: Option<&Entry>) -> Self {
        Self::with(launch, Desk::new(shelf, wake), entry)
    }

    /// The same, doing its work on the disk where it stands. For a test.
    #[cfg(test)]
    pub(crate) fn inline(launch: Launch, shelf: Shelf, entry: Option<&Entry>) -> Self {
        Self::with(launch, Desk::inline(shelf), entry)
    }

    fn with(launch: Launch, desk: Desk, entry: Option<&Entry>) -> Self {
        let (icon, color) = entry.map_or_else(Default::default, |entry| {
            (entry.record.icon.clone(), entry.record.color.clone())
        });
        Self {
            launch,
            desk,
            opened: None,
            workspace: None,
            icon,
            color,
            kept: None,
            #[cfg(windows)]
            taskbar: taskbar::Taskbar::default(),
        }
    }

    /// The mark and the color that stand for the app.
    pub(crate) fn mark(&self) -> (char, Option<(u8, u8, u8)>) {
        (super::glyph(&self.icon), super::rgb(&self.color))
    }

    /// The name of the workspace the window is for, while it is showing it.
    pub(crate) fn workspace_name(&self) -> Option<&str> {
        self.workspace.as_deref().filter(|_| !self.missing())
    }

    /// The window was started for a workspace that the profile no longer
    /// has. Koru opened another in its place, and the app is not shown it.
    pub(crate) fn missing(&self) -> bool {
        self.launch.workspace.is_some()
            && self.opened.is_some()
            && self.opened != self.launch.workspace
    }

    /// The workspace Koru opened for this process, whether or not it is the
    /// one the window is for: where *Open Koru* goes.
    pub(crate) fn opened(&self) -> Option<WorkspaceId> {
        self.opened
    }

    /// The process was told which workspace it is on. Returns the workspace
    /// the app may see: that one, or none when it is not the one the window
    /// was started for.
    ///
    /// **The workspace is fixed.** A window started for one workspace never
    /// shows its app another, whatever Koru opened in its place.
    pub(crate) fn fixed(
        &mut self,
        current: Option<WorkspaceId>,
        workspaces: &[WorkspaceEntry],
    ) -> Option<WorkspaceId> {
        self.opened = current;
        self.workspace = workspaces
            .iter()
            .find(|entry| Some(entry.id) == current)
            .map(|entry| entry.name.clone());
        if self.missing() {
            return None;
        }
        if let Some(workspace) = current
            && self.kept != Some(workspace)
        {
            self.kept = Some(workspace);
            self.desk.ask(Work::Keep {
                id: self.launch.app.clone(),
                workspace: workspace.to_storage(),
            });
            #[cfg(windows)]
            self.taskbar.claim(&self.launch, workspace);
        }
        current
    }

    /// Read the app's record again: its name, its mark, and whether it is
    /// still there.
    pub(crate) fn refresh(&mut self) {
        self.desk.ask(Work::List);
    }

    /// What was found out since this was last asked.
    pub(crate) fn poll(&mut self, name: &str, engine: &mut TextEngine) -> Vec<News> {
        let mut news = Vec::new();
        for done in self.desk.take() {
            match done {
                Done::Listed(listed) => {
                    match listed.into_iter().find(|app| *app.id() == self.launch.app) {
                        Some(Listed::App(entry)) => {
                            self.icon.clone_from(&entry.record.icon);
                            self.color.clone_from(&entry.record.color);
                            news.push(News::Is(entry));
                        }
                        // Made by a newer Koru, or not readable: it is
                        // there, and what is on screen stays.
                        Some(_) => {}
                        None => news.push(News::Gone),
                    }
                }
                #[cfg(windows)]
                Done::Icon(Ok(path)) => self.taskbar.pictured(path),
                _ => {}
            }
        }
        // The last word on the name is the newest record's.
        let name = news
            .iter()
            .rev()
            .find_map(|news| match news {
                News::Is(entry) => Some(entry.record.name.as_str()),
                News::Gone => None,
            })
            .unwrap_or(name);
        #[cfg(windows)]
        {
            let (glyph, color) = self.mark();
            let look = look(&self.icon, &self.color);
            if let Some(bytes) = self
                .taskbar
                .sync(&self.launch, name, &look, glyph, color, engine)
            {
                self.desk.ask(Work::Icon {
                    id: self.launch.app.clone(),
                    look,
                    bytes,
                });
            }
        }
        #[cfg(not(windows))]
        let _ = (name, engine);
        news
    }

    /// The window exists now, and can be told apart on the taskbar.
    #[cfg(windows)]
    pub(crate) fn attach(&mut self, host: koru_workspace_host::native_surface::SurfaceHost) {
        let icon = self
            .desk
            .store()
            .and_then(|store| store.icon_path(&self.launch.app, &look(&self.icon, &self.color)));
        self.taskbar.attach(host, icon);
        if let Some(workspace) = self.kept {
            self.taskbar.claim(&self.launch, workspace);
        }
    }
}

/// What Windows is told about the window, and the picture it is given.
#[cfg(windows)]
mod taskbar {
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, TryRecvError, channel};

    use koru_core::WorkspaceId;
    use koru_draw::text::TextEngine;
    use koru_workspace_host::native_surface::SurfaceHost;
    use winit::platform::windows::WindowExtWindows;
    use winit::window::Icon;

    use super::{Launch, MASTER, single};
    use crate::taskbar::app::Identity;

    /// The two sizes a window shows, and the file a pin is given.
    type Rendered = Option<(Icon, Icon, Vec<u8>)>;

    #[derive(Default)]
    pub(super) struct Taskbar {
        host: Option<SurfaceHost>,
        identity: Option<Identity>,
        /// Where the picture's file is, once it is known to be there.
        icon: Option<PathBuf>,
        /// The look the window's own icon was last drawn for, and how large.
        drawn: Option<(String, u32)>,
        pending: Option<Receiver<Rendered>>,
        /// What Windows was last told: the name and the picture's file.
        told: Option<(String, PathBuf)>,
        claimed: Option<String>,
    }

    impl Taskbar {
        pub(super) fn attach(&mut self, host: SurfaceHost, expected: Option<PathBuf>) {
            self.identity = Identity::bind(&host);
            // One look at the disk, before the window is first shown: a pin
            // made earlier has the file already, and the window can say who
            // it is at once instead of standing under Koru's button first.
            self.icon = expected.filter(|path| path.is_file());
            self.host = Some(host);
        }

        /// This process shows the app for `workspace`: it holds that claim,
        /// and its window says so.
        pub(super) fn claim(&mut self, launch: &Launch, workspace: WorkspaceId) {
            let key = launch.claim(workspace);
            if self.claimed.as_deref() != Some(&key) {
                single::claim(&key);
                self.claimed = Some(key);
            }
            if let (Some(host), Some(key)) = (&self.host, &self.claimed) {
                single::mark(host.window(), key);
            }
        }

        /// The picture's file is on the disk, at `path`.
        pub(super) fn pictured(&mut self, path: PathBuf) {
            self.icon = Some(path);
        }

        /// Keep the window's icon and what Windows knows of it as the app
        /// is now. Returns the bytes of a picture file that has yet to be
        /// written.
        pub(super) fn sync(
            &mut self,
            launch: &Launch,
            name: &str,
            look: &str,
            glyph: char,
            color: Option<(u8, u8, u8)>,
            engine: &mut TextEngine,
        ) -> Option<Vec<u8>> {
            let host = self.host.as_ref()?;
            let size = (32.0 * host.window().scale_factor())
                .round()
                .clamp(16.0, 128.0) as u32;
            if self
                .drawn
                .as_ref()
                .is_none_or(|drawn| (drawn.0.as_str(), drawn.1) != (look, size))
            {
                let fresh = self.drawn.as_ref().is_none_or(|drawn| drawn.0 != look);
                if fresh && self.drawn.is_some() {
                    // Another look is another file, not yet written.
                    self.icon = None;
                }
                self.drawn = Some((look.to_owned(), size));
                let mut scene = vello::Scene::new();
                super::picture(&mut scene, engine, glyph, color);
                let (send, receive) = channel();
                host.render_icon(scene, MASTER, move |pixels| {
                    let _ = send.send(pixels.and_then(|pixels| rendered(pixels, size)));
                });
                // The one before is dropped with its receiver, so a late
                // picture cannot replace a newer look.
                self.pending = Some(receive);
            }
            let mut file = None;
            if let Some(receive) = &self.pending {
                match receive.try_recv() {
                    Err(TryRecvError::Empty) => {}
                    result => {
                        self.pending = None;
                        if let Ok(Some((small, large, bytes))) = result {
                            host.window().set_window_icon(Some(small));
                            host.window().set_taskbar_icon(Some(large));
                            if self.icon.is_none() {
                                file = Some(bytes);
                            }
                        }
                    }
                }
            }
            // Told only once the file is there: Windows reads what a pin
            // runs and shows at the moment it is given the name.
            if let (Some(identity), Some(icon)) = (&self.identity, &self.icon)
                && self
                    .told
                    .as_ref()
                    .is_none_or(|told| (told.0.as_str(), &told.1) != (name, icon))
                && let Ok(exe) = std::env::current_exe()
            {
                identity.tell([
                    launch.pin_command(&exe),
                    format!("{},0", icon.display()),
                    name.to_owned(),
                    launch.identity(koru_channel::segment(), crate::build_stamp::branch()),
                ]);
                self.told = Some((name.to_owned(), icon.clone()));
            }
            file
        }
    }

    fn rendered(pixels: koru_window::offscreen::Rgba, size: u32) -> Rendered {
        let master = image::RgbaImage::from_raw(MASTER, MASTER, pixels.bytes)?;
        let icon = |side| {
            let pixels = koru_draw::brand::resample_icon(&master, side);
            Icon::from_rgba(pixels.into_raw(), side, side).ok()
        };
        Some((icon(size / 2)?, icon(size)?, super::ico(&master)?))
    }
}

#[cfg(test)]
mod tests;
