// SPDX-License-Identifier: MPL-2.0

//! Native clipping for softly rounded utility windows.
//!
//! DX12 surfaces created from an HWND advertise only opaque composition through
//! wgpu 28. A zero-alpha Vello clear therefore becomes black on Windows. A
//! window region is the reliable boundary there: pixels outside the surface do
//! not belong to the window and cannot be composited as an opaque rectangle.

use koru_draw::geometry::Rect;

/// A bubble and its optional count capsule, in the logical coordinates in
/// which they were painted. Their union is also the native hit target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FloatingShape {
    pub body: Rect,
    pub radius: f32,
    pub badge: Option<Rect>,
}

impl FloatingShape {
    /// Refuse a platform without native clipping. A transparent rectangle
    /// would still intercept clicks outside the shape.
    #[cfg(not(windows))]
    pub fn apply(self, _window: &winit::window::Window, _scale: f64) -> bool {
        false
    }

    #[cfg(windows)]
    pub fn apply(self, window: &winit::window::Window, scale: f64) -> bool {
        let size = window.inner_size();
        let Some((body, badge)) = self.regions(size.width, size.height, scale) else {
            return false;
        };
        install(window, body, badge)
    }

    #[cfg(any(windows, test))]
    fn regions(
        self,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Option<(RegionGeometry, Option<RegionGeometry>)> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let region = |rect: Rect, radius: f32| {
            let edge = |v: f32, limit: u32| {
                let px = (f64::from(v) * scale).round();
                (0.0..=f64::from(limit.min(i32::MAX as u32)))
                    .contains(&px)
                    .then_some(px as i32)
            };
            let left = edge(rect.x, width)?;
            let top = edge(rect.y, height)?;
            let right = edge(rect.x + rect.w, width)?;
            let bottom = edge(rect.y + rect.h, height)?;
            if right <= left || bottom <= top || !radius.is_finite() || radius <= 0.0 {
                return None;
            }
            let diameter = (2.0 * f64::from(radius) * scale)
                .round()
                .clamp(1.0, f64::from((right - left).min(bottom - top)))
                as i32;
            Some(RegionGeometry {
                left,
                top,
                right,
                bottom,
                diameter,
            })
        };
        let body = region(self.body, self.radius)?;
        let badge = match self.badge {
            Some(rect) => Some(region(rect, rect.h.min(rect.w) / 2.0)?),
            None => None,
        };
        Some((body, badge))
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionGeometry {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    diameter: i32,
}

#[cfg(any(windows, test))]
fn geometry(width: u32, height: u32, scale_factor: f64) -> Option<RegionGeometry> {
    let width = i32::try_from(width).ok()?;
    let height = i32::try_from(height).ok()?;
    if width <= 0 || height <= 0 {
        return None;
    }
    let diameter = (f64::from(koru_draw::theme::PAGE_RADIUS) * 2.0 * scale_factor)
        .round()
        .clamp(1.0, f64::from(width.min(height))) as i32;
    Some(RegionGeometry {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
        diameter,
    })
}

#[cfg(windows)]
pub(crate) fn apply(window: &winit::window::Window) -> bool {
    let size = window.inner_size();
    let Some(g) = geometry(size.width, size.height, window.scale_factor()) else {
        return false;
    };
    install(window, g, None)
}

#[cfg(windows)]
fn install(
    window: &winit::window::Window,
    g: RegionGeometry,
    badge: Option<RegionGeometry>,
) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{DeleteObject, SetWindowRgn};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return false;
    };
    let hwnd = handle.hwnd.get() as *mut core::ffi::c_void;

    let Some(region) = native_region(g, badge) else {
        return false;
    };
    // SAFETY: this runs on the HWND's creator thread. SetWindowRgn takes
    // ownership of a successfully installed region. On failure it remains ours.
    unsafe {
        if SetWindowRgn(hwnd, region, 1) == 0 {
            DeleteObject(region);
            return false;
        }
    }
    true
}

/// The caller gives the returned region to the OS or deletes it.
#[cfg(windows)]
fn native_region(
    g: RegionGeometry,
    badge: Option<RegionGeometry>,
) -> Option<windows_sys::Win32::Graphics::Gdi::HRGN> {
    use windows_sys::Win32::Graphics::Gdi::{CombineRgn, CreateRoundRectRgn, DeleteObject, RGN_OR};

    // SAFETY: every region handle is checked before use. CombineRgn can
    // write back to its first input. It never owns the second input.
    unsafe {
        let region = CreateRoundRectRgn(g.left, g.top, g.right, g.bottom, g.diameter, g.diameter);
        if region.is_null() {
            return None;
        }
        if let Some(b) = badge {
            let count =
                CreateRoundRectRgn(b.left, b.top, b.right, b.bottom, b.diameter, b.diameter);
            if count.is_null() {
                DeleteObject(region);
                return None;
            }
            let combined = CombineRgn(region, region, count, RGN_OR);
            DeleteObject(count);
            if combined == 0 {
                DeleteObject(region);
                return None;
            }
        }
        Some(region)
    }
}

#[cfg(not(windows))]
pub(crate) fn apply(_window: &winit::window::Window) -> bool {
    true
}

#[cfg(test)]
mod tests;
