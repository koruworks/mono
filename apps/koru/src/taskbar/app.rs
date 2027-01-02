// SPDX-License-Identifier: MPL-2.0
//! What Windows is told about an app's own window, so the taskbar gives it
//! a button and a pin of its own instead of putting it under Koru's.
//!
//! The method is the Bots window's ([`super::bots`]): a name for the window
//! to be grouped under, what to call it, its picture, and the line that
//! opens it again when it is pinned and not running.
use windows::{
    Win32::{
        Foundation::{HWND, PROPERTYKEY},
        System::Com::StructuredStorage::PROPVARIANT,
        UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow},
    },
    core::GUID,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

// PKEY_AppUserModel_RelaunchCommand, RelaunchIconResource,
// RelaunchDisplayNameResource and ID, in that order. Explorer reads the
// first three at the moment the fourth is given.
const PROPERTIES: [u32; 4] = [2, 3, 4, 5];
const ID: u32 = 5;

fn key(pid: u32) -> PROPERTYKEY {
    PROPERTYKEY {
        fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
        pid,
    }
}

pub(crate) struct Identity {
    store: IPropertyStore,
    // The window must outlive what was said about it.
    _host: koru_workspace_host::native_surface::SurfaceHost,
}

impl Identity {
    /// The window's own place for what the taskbar is told. `None` where
    /// Windows gives none; the window then stands under Koru's button.
    pub(crate) fn bind(host: &koru_workspace_host::native_surface::SurfaceHost) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = host.window().window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: winit owns this live HWND on the current UI thread.
        let store: windows::core::Result<IPropertyStore> =
            unsafe { SHGetPropertyStoreForWindow(HWND(handle.hwnd.get() as _)) };
        store
            .inspect_err(
                |error| tracing::warn!(%error, "Could not reach an app window's taskbar identity"),
            )
            .ok()
            .map(|store| Self {
                store,
                _host: host.clone(),
            })
    }

    /// Say who the window is: the line its pin runs, its picture, its name,
    /// and the name it is grouped under, in that order.
    ///
    /// The group's name is taken away first and given last. Explorer reads
    /// the other three when it is given, so a new name or picture is only
    /// taken up by giving it again.
    pub(crate) fn tell(&self, values: [String; 4]) {
        unsafe {
            let _ = self.store.SetValue(&key(ID), &PROPVARIANT::default());
        }
        for (pid, value) in PROPERTIES.into_iter().zip(values) {
            if let Err(error) = unsafe {
                self.store
                    .SetValue(&key(pid), &PROPVARIANT::from(value.as_str()))
            } {
                tracing::warn!(%error, "Could not set an app window's taskbar identity");
                return;
            }
        }
    }
}

impl Drop for Identity {
    fn drop(&mut self) {
        // SHGetPropertyStoreForWindow asks for every value to be emptied
        // before the window goes.
        for pid in PROPERTIES.into_iter().rev() {
            unsafe {
                let _ = self.store.SetValue(&key(pid), &PROPVARIANT::default());
            }
        }
    }
}
