// SPDX-License-Identifier: MPL-2.0

//! Dirty-region partial GPU rendering for ambient-only redraws.
//!
//! When only ambient visual clocks tick (swaying Bot faces, turning tab
//! spinners) and nothing else changed, re-rasterizing a full 3440x1440 window
//! through Vello's compute pipeline is wasted GPU work. Instead, each full
//! frame renders into a per-pane retained `Rgba8Unorm` texture (`COPY_DST`),
//! and eligible ambient-only frames render only the small self-contained dirty
//! patches into a grown-only scratch texture (`COPY_SRC`), copy each patch onto
//! the retained texture at its exact integer physical-pixel origin, and blit
//! the retained texture to the swapchain.

use vello::kurbo::Affine;
use vello::peniko::Color;
use vello::wgpu;
use vello::{Renderer, Scene};

use koru_draw::geometry::Rect;

#[cfg(test)]
mod tests;

/// One self-contained ambient patch rendered onto a small scratch texture and
/// copied into the retained window frame without re-rasterizing the full
/// viewport.
pub struct AmbientPatch {
    pub origin_x: u32,
    pub origin_y: u32,
    pub width: u32,
    pub height: u32,
    pub base_color: Color,
    pub scene: Scene,
}

impl AmbientPatch {
    /// Quantize a logical rectangle to integer physical pixels inside
    /// `(viewport_w, viewport_h)`, compute the exact shifted transform
    /// `Affine::translate((-origin_x, -origin_y)) * Affine::scale(scale_zoom)`
    /// (preserving identical subpixel phase and glyph hinting), and invoke
    /// `draw` to populate the patch scene.
    pub fn from_logical(
        logical: Rect,
        scale_zoom: f64,
        viewport_w: u32,
        viewport_h: u32,
        base_color: Color,
        draw: impl FnOnce(&mut Scene, Affine),
    ) -> Option<Self> {
        let (origin_x, origin_y, width, height) =
            quantize_logical_rect(logical, scale_zoom, viewport_w, viewport_h)?;
        let patch_root = Affine::translate((-f64::from(origin_x), -f64::from(origin_y)))
            * Affine::scale(scale_zoom);
        let mut scene = Scene::new();
        draw(&mut scene, patch_root);
        Some(Self {
            origin_x,
            origin_y,
            width,
            height,
            base_color,
            scene,
        })
    }

    /// True when the patch stays strictly inside the 1 px window hairline
    /// border so copying it never overwrites `koru_window::hairline::draw`.
    pub(crate) fn is_hairline_safe(&self, viewport_w: u32, viewport_h: u32) -> bool {
        self.width > 0
            && self.height > 0
            && self.origin_x >= 1
            && self.origin_y >= 1
            && self
                .origin_x
                .checked_add(self.width)
                .is_some_and(|x| x.saturating_add(1) <= viewport_w)
            && self
                .origin_y
                .checked_add(self.height)
                .is_some_and(|y| y.saturating_add(1) <= viewport_h)
    }
}

/// Convert a logical rectangle to an integer physical-pixel `(x, y, w, h)`
/// box clamped within `(viewport_w, viewport_h)`.
pub(crate) fn quantize_logical_rect(
    logical: Rect,
    scale_zoom: f64,
    viewport_w: u32,
    viewport_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if !scale_zoom.is_finite()
        || scale_zoom <= 0.0
        || logical.w <= 0.0
        || logical.h <= 0.0
        || viewport_w == 0
        || viewport_h == 0
    {
        return None;
    }
    let min_x = (f64::from(logical.x) * scale_zoom)
        .floor()
        .clamp(0.0, f64::from(viewport_w)) as u32;
    let min_y = (f64::from(logical.y) * scale_zoom)
        .floor()
        .clamp(0.0, f64::from(viewport_h)) as u32;
    let max_x = (f64::from(logical.x + logical.w) * scale_zoom)
        .ceil()
        .clamp(0.0, f64::from(viewport_w)) as u32;
    let max_y = (f64::from(logical.y + logical.h) * scale_zoom)
        .ceil()
        .clamp(0.0, f64::from(viewport_h)) as u32;
    if max_x <= min_x || max_y <= min_y {
        return None;
    }
    Some((min_x, min_y, max_x - min_x, max_y - min_y))
}

/// Gate partial rendering: requires at least one patch, every patch strictly
/// inside the hairline-safe interior, and total rasterized area below 25% of
/// the viewport (otherwise a single full-frame pass is preferable).
pub(crate) fn should_use_partial(
    patches: &[AmbientPatch],
    viewport_w: u32,
    viewport_h: u32,
) -> bool {
    if patches.is_empty() || viewport_w < 3 || viewport_h < 3 {
        return false;
    }
    let total_viewport = u64::from(viewport_w) * u64::from(viewport_h);
    let mut patch_pixels = 0u64;
    for patch in patches {
        if !patch.is_hairline_safe(viewport_w, viewport_h) {
            return false;
        }
        patch_pixels =
            patch_pixels.saturating_add(u64::from(patch.width) * u64::from(patch.height));
        if patch_pixels * 4 >= total_viewport {
            return false;
        }
    }
    true
}

/// Round a scratch texture dimension up to a 64 px multiple so the texture is
/// grown-only and never reallocated between slightly different patch sizes.
pub(crate) fn scratch_extent(required: u32) -> u32 {
    required.max(64).next_multiple_of(64)
}

/// Per-pane retained full-frame texture that supports `COPY_DST` patching.
pub(crate) struct RetainedFrame {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
    pub valid: bool,
    pub scale_zoom_bits: u64,
    pub theme_ptr: usize,
}

impl RetainedFrame {
    pub(crate) fn ensure<'a>(
        slot: &'a mut Option<Self>,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> &'a mut Self {
        let recreate = slot
            .as_ref()
            .is_none_or(|frame| frame.width != width || frame.height != height);
        if recreate {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("koru retained frame"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            *slot = Some(Self {
                texture,
                view,
                width,
                height,
                valid: false,
                scale_zoom_bits: 0,
                theme_ptr: 0,
            });
        }
        slot.as_mut().expect("retained frame allocated")
    }

    pub(crate) fn matches(
        &self,
        width: u32,
        height: u32,
        scale_zoom: f64,
        theme_ptr: usize,
    ) -> bool {
        self.valid
            && self.width == width
            && self.height == height
            && self.scale_zoom_bits == scale_zoom.to_bits()
            && self.theme_ptr == theme_ptr
    }

    pub(crate) fn mark_valid(&mut self, scale_zoom: f64, theme_ptr: usize) {
        self.valid = true;
        self.scale_zoom_bits = scale_zoom.to_bits();
        self.theme_ptr = theme_ptr;
    }

    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
    }
}

/// Reusable per-device scratch texture for small ambient patches.
pub(crate) struct PatchScratch {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
}

impl PatchScratch {
    pub(crate) fn ensure<'a>(
        slot: &'a mut Option<Self>,
        device: &wgpu::Device,
        req_w: u32,
        req_h: u32,
    ) -> &'a Self {
        let grow = slot
            .as_ref()
            .is_none_or(|s| s.width < req_w || s.height < req_h);
        if grow {
            let width = scratch_extent(req_w.max(slot.as_ref().map_or(0, |s| s.width)));
            let height = scratch_extent(req_h.max(slot.as_ref().map_or(0, |s| s.height)));
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("koru ambient patch scratch"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            *slot = Some(Self {
                texture,
                view,
                width,
                height,
            });
        }
        slot.as_ref().expect("patch scratch allocated")
    }
}

/// Render each dirty patch into `scratch` and copy it onto `retained.texture`.
pub(crate) fn apply_patches(
    renderer: &mut Renderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    scratch: &PatchScratch,
    retained: &RetainedFrame,
    patches: &mut [AmbientPatch],
) -> Result<(), vello::Error> {
    let aa = koru_window::renderer::window_antialiasing();
    for patch in patches.iter_mut() {
        koru_window::renderer::prepare_window_text(&mut patch.scene);
        renderer.render_to_texture(
            device,
            queue,
            &patch.scene,
            &scratch.view,
            &vello::RenderParams {
                base_color: patch.base_color,
                width: patch.width,
                height: patch.height,
                antialiasing_method: aa,
            },
        )?;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("ambient patch copy"),
        });
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &scratch.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &retained.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: patch.origin_x,
                    y: patch.origin_y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: patch.width,
                height: patch.height,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
    }
    Ok(())
}
