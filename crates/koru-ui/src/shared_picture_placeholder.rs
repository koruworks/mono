// SPDX-License-Identifier: MPL-2.0

//! The scoped picture status inside an existing picture box.
use crate::button::{ActionButton, ActionStyle};
use koru_draw::{
    ImageCache,
    el::{self, Align, FrameCx, Length, TextCache},
    geometry::Rect,
    image::{ImageViewScope, PictureTransferAction},
    scene::draw_layout,
    text::TextEngine,
    theme::{self, Space},
};
use vello::{Scene, kurbo::Affine};

const STATUS: &str = "Shared picture status";
const DESCRIPTION: &str = "Picture availability";
const ACTION: &str = "Picture action";

#[derive(Clone, Debug, PartialEq)]
pub struct Control {
    pub description: String,
    pub action: Option<PictureTransferAction>,
    pub bounds: Option<Rect>,
    pub scope: ImageViewScope,
    pub hash: String,
}

pub fn paint(
    scene: &mut Scene,
    root: Affine,
    engine: &mut TextEngine,
    bounds: Rect,
    images: &ImageCache,
    hash: &str,
) -> Option<Control> {
    let lang = koru_i18n::current();
    let description = images.shared_picture_description(lang, hash)?;
    let action = images.shared_picture_action(hash);
    let mut control = Control {
        description,
        action,
        bounds: None,
        scope: images.view_scope(),
        hash: hash.to_owned(),
    };

    let cx = FrameCx::root();
    let pad = Space::S3.px(cx.profile);
    let gap = Space::S1.px(cx.profile);
    let width = bounds.w - pad * 2.0;
    let height = bounds.h - pad * 2.0;
    if width <= 0.0 || height <= 0.0 {
        return Some(control);
    }
    let button = action.and_then(|action| {
        let button = ActionButton::new(action.label(lang), ActionStyle::Secondary, None);
        let measured = button.width(engine);
        (measured <= width && ActionButton::H <= height).then_some((button, measured))
    });
    let button_height = button.as_ref().map_or(0.0, |_| ActionButton::H);
    let text = engine.simple_layout_wrapped(&control.description, theme::role::meta(), width);
    let text_height = text.height();
    let show_text = text.width() <= width
        && text_height
            + if button.is_some() {
                gap + button_height
            } else {
                0.0
            }
            <= height;
    let tree = el::col(STATUS)
        .pad(Space::S3)
        .gap(Space::S1)
        .children(show_text.then(|| {
            el::boxed(DESCRIPTION)
                .h(Length::Runtime(text_height, "availability text layout"))
                .w(Length::Runtime(text.width(), "availability text layout"))
                .align_self(Align::Centre)
        }))
        .children(button.as_ref().map(|(_, measured)| {
            el::boxed(ACTION)
                .h(Length::Runtime(ActionButton::H, "ActionButton::H"))
                .w(Length::Runtime(*measured, "ActionButton::width"))
                .align_self(Align::Centre)
        }));
    let content_height = button_height
        + if show_text {
            text_height + if button.is_some() { gap } else { 0.0 }
        } else {
            0.0
        };
    let frame_height = content_height + pad * 2.0;
    let area = Rect::new(
        bounds.x,
        bounds.y + (bounds.h - frame_height) * 0.5,
        bounds.w,
        frame_height,
    );
    let frame = tree.layout(engine, &mut TextCache::default(), area, cx);
    control.bounds = frame.rect_of(ACTION);
    frame.paint_host(&tree, scene, root, |node, scene, transform| {
        match node.name {
            DESCRIPTION => draw_layout(
                scene,
                transform,
                &text,
                node.rect.x,
                node.rect.y,
                Some(theme::p().text_dim),
            ),
            ACTION => {
                if let Some((button, _)) = button {
                    button.draw(scene, transform, engine, node.rect, false);
                }
            }
            _ => {}
        }
    });
    Some(control)
}

#[cfg(test)]
mod tests;
