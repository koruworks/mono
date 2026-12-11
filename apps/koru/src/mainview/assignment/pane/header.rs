// SPDX-License-Identifier: MPL-2.0

//! One measured frame for draw, hit testing, keyboard and AccessKit.
use super::*;
use crate::bots::{
    faces,
    view::controls::{ButtonLeaf, IconLeaf},
};
use koru_draw::{
    el::{
        El, Frame, FrameCx, Interaction, Key as Id, Role, TextCache, boxed, col, divider, leaf,
        row, text,
    },
    geometry::Rect,
    icons, scene,
    text::TextEngine,
    theme::{self, Ink, Line, Space, Surface, alias, roles},
};
use koru_i18n::{Lang, t};
use koru_ui::button::ActionStyle;
use vello::{Scene, kurbo::Affine};
use winit::keyboard::{Key as Input, ModifiersState, NamedKey};

pub(super) const SURFACE: &str = "assignment-pane";
const BODY: Id = Id::surface(SURFACE, "body");
const SWITCH: Id = Id::surface(SURFACE, "switch");
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Control {
    Open,
    Close,
    Origin,
    Retry,
    Thread,
    Artifacts,
}
impl Control {
    fn id(self) -> Id {
        Id::surface(
            SURFACE,
            match self {
                Self::Open => "tab",
                Self::Close => "close",
                Self::Origin => "origin",
                Self::Retry => "retry",
                Self::Thread => "thread",
                Self::Artifacts => "artifacts",
            },
        )
    }
    pub(super) fn label(self, lang: Lang) -> &'static str {
        t(
            lang,
            match self {
                Self::Open => Key::AssignmentPaneOpen,
                Self::Close => Key::ViewerClose,
                Self::Origin => Key::AssignmentOriginOpen,
                Self::Retry => Key::BotsRetry,
                Self::Thread => Key::AssignmentPaneThread,
                Self::Artifacts => Key::ArtifactsTitle,
            },
        )
    }
}

struct Layout {
    segments: Vec<(Control, Rect)>,
    area: Rect,
    lang: Lang,
    tree: El,
    frame: Frame,
    interaction: Interaction,
    cx: FrameCx,
}

#[derive(Default)]
pub(super) struct Header {
    pub(super) focus: Option<Control>,
    hot: Option<Control>,
    cache: TextCache,
    layout: Option<Layout>,
}
impl Header {
    pub(super) fn invalidate(&mut self) {
        self.layout = None;
    }
    pub(super) fn controls(&self) -> impl Iterator<Item = (Control, Rect)> + '_ {
        [
            Control::Open,
            Control::Close,
            Control::Origin,
            Control::Retry,
        ]
        .into_iter()
        .filter_map(|c| {
            let r = self.layout.as_ref()?.frame.node(c.id())?.rect;
            (r.w > 0. && r.h > 0.).then_some((c, r))
        })
        .chain(self.layout.iter().flat_map(|l| l.segments.iter().copied()))
    }
    fn hit(&self, x: f32, y: f32) -> Option<Control> {
        self.controls()
            .find(|(_, r)| r.contains(x, y))
            .map(|(c, _)| c)
    }
    pub(super) fn body(&self) -> Option<Rect> {
        Some(self.layout.as_ref()?.frame.node(BODY)?.rect)
    }
}

impl Pane {
    fn switch_labels(&self, lang: Lang) -> Option<[String; 2]> {
        let count = self.session.as_ref()?.summary.artifact_count;
        if count == 0 {
            return None;
        }
        let mut labels = [
            t(lang, Key::AssignmentPaneThread).to_owned(),
            format!("{} ({count})", t(lang, Key::ArtifactsTitle)),
        ];
        if lang.is_rtl() {
            labels.reverse();
        }
        Some(labels)
    }
    pub(super) fn status(&self, lang: Lang) -> &'static str {
        let key = match self.session.as_ref().map(|s| s.summary.status) {
            Some(ReferenceStatus::NeedsYou) => Key::AssignmentNeedsYou,
            Some(ReferenceStatus::Working) => Key::AssignmentWorking,
            Some(ReferenceStatus::Stopped) => Key::AssignmentStopped,
            Some(ReferenceStatus::Failed) => Key::AssignmentFailed,
            Some(ReferenceStatus::Replied) => Key::AssignmentReplied,
            Some(_) => Key::AssignmentPaneThread,
            None => self.error.unwrap_or(Key::AssignLoading),
        };
        t(lang, key)
    }
    fn tree(
        &self,
        engine: &mut TextEngine,
        lang: Lang,
        origin: bool,
        interaction: Interaction,
    ) -> El {
        let rtl = lang.is_rtl();
        let action = |engine: &mut TextEngine, c: Control| {
            let label = c.label(lang);
            let el = if c == Control::Close {
                leaf(
                    "Close thread",
                    IconLeaf {
                        glyph: icons::WINDOW_CLOSE,
                        disabled: false,
                    },
                )
            } else {
                leaf(
                    "Thread action",
                    ButtonLeaf::new(
                        engine,
                        label.into(),
                        ActionStyle::Secondary,
                        false,
                        interaction.focused == Some(c.id()),
                    ),
                )
            };
            el.semantic()
                .id(c.id())
                .hit()
                .focusable()
                .semantics(Role::Button)
                .name_text(label)
        };
        let mut title = row("Thread header")
            .items_center()
            .pad_x(alias::NAV_PAD)
            .pad_y(Space::S2)
            .gap(Space::S2);
        let close = action(engine, Control::Close);
        let mut column = col("Assignment thread").bg(Surface::Ground);
        if let Some(s) = &self.session {
            let face = leaf(
                "Bot face",
                faces::FaceLeaf::still(s.bot.avatar, &s.bot.name, faces::HEADER_FACE),
            )
            .decorative();
            let label = col("Bot identity")
                .fill()
                .gap(Space::S1)
                .child(
                    text(s.bot.name.clone())
                        .named("Bot name")
                        .role(roles::POPOVER_HEADING)
                        .emphasis(true)
                        .truncate(),
                )
                .child(
                    text(self.status(lang))
                        .named("Assignment status")
                        .role(roles::META)
                        .ink(Ink::Secondary)
                        .truncate(),
                );
            let open = action(engine, Control::Open);
            title = if rtl {
                title.child(close).child(open).child(label).child(face)
            } else {
                title.child(face).child(label).child(open).child(close)
            };
            column = column.child(title).child(divider(Line::Divider));
            let mut context = row("Thread context")
                .items_center()
                .pad_x(alias::NAV_PAD)
                .pad_y(Space::S2)
                .gap(Space::S2);
            let caption = s
                .summary
                .origin
                .as_ref()
                .map(|o| o.title_snapshot.as_str())
                .filter(|label| !label.is_empty())
                .unwrap_or(&s.summary.title);
            let caption = text(caption.to_owned())
                .named("Source title")
                .role(roles::META)
                .ink(Ink::Secondary)
                .fill()
                .truncate();
            context = if origin {
                let link = action(engine, Control::Origin);
                if rtl {
                    context.child(link).child(caption)
                } else {
                    context.child(caption).child(link)
                }
            } else {
                context.child(caption)
            };
            column = column.child(context).child(divider(Line::Divider));
            if let Some(labels) = self.switch_labels(lang) {
                let selected = usize::from(self.list.is_some() != rtl);
                let hover = [Control::Thread, Control::Artifacts]
                    .into_iter()
                    .find(|c| {
                        interaction.focused == Some(c.id()) || interaction.hot == Some(c.id())
                    })
                    .map(|c| usize::from((c == Control::Artifacts) != rtl));
                column = column.child(
                    row("Thread sections")
                        .pad_x(alias::NAV_PAD)
                        .pad_y(Space::S2)
                        .child(
                            leaf(
                                "Thread or artifacts",
                                crate::bots::view::controls::ChoiceLeaf::new(
                                    engine, labels, selected, hover, false,
                                ),
                            )
                            .semantic()
                            .id(SWITCH)
                            .fill()
                            .semantics(Role::Group)
                            .name_text(t(lang, Key::ArtifactsTitle)),
                        ),
                );
            }
        } else {
            let heading = text(t(lang, Key::AssignmentPaneThread))
                .role(roles::POPOVER_HEADING)
                .fill()
                .truncate();
            title = if rtl {
                title.child(close).child(heading)
            } else {
                title.child(heading).child(close)
            };
            column = column.child(title).child(divider(Line::Divider)).child(
                text(self.status(lang))
                    .named("Thread notice")
                    .role(roles::META)
                    .pad(Space::S3)
                    .wrap(),
            );
            if self.error.is_some() {
                column = column.child(
                    row("Retry opening")
                        .pad_x(alias::NAV_PAD)
                        .child(action(engine, Control::Retry)),
                );
            }
        }
        column.child(boxed("Conversation").id(BODY).fill())
    }

    pub(super) fn measure(
        &mut self,
        engine: &mut TextEngine,
        lang: Lang,
        area: Rect,
        origin: bool,
        focused: bool,
    ) {
        let interaction = Interaction {
            hot: self.header.hot.map(Control::id),
            pressed: None,
            focused: self.header.focus.filter(|_| focused).map(Control::id),
        };
        let cx = FrameCx::root().with_interaction(interaction);
        if self.header.layout.as_ref().is_some_and(|l| {
            l.area == area
                && l.lang == lang
                && l.interaction == interaction
                && std::ptr::eq(cx.theme, l.cx.theme)
                && cx.contrast == l.cx.contrast
                && cx.profile == l.cx.profile
        }) {
            return;
        }
        let tree = self.tree(engine, lang, origin, interaction);
        let frame = tree.layout(engine, &mut self.header.cache, area, cx);
        let mut segments = Vec::new();
        if let Some(labels) = self.switch_labels(lang)
            && let Some(node) = frame.node(SWITCH)
        {
            let mut controls = [Control::Thread, Control::Artifacts];
            if lang.is_rtl() {
                controls.reverse();
            }
            segments.extend(
                controls
                    .into_iter()
                    .zip(crate::bots::view::controls::segments(
                        engine, &labels, node.rect,
                    )),
            );
        }
        self.header.layout = Some(Layout {
            segments,
            area,
            lang,
            tree,
            frame,
            interaction,
            cx,
        });
    }
}

impl MainView {
    pub(crate) fn draw_assignment_pane(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        area: Rect,
        caret_on: bool,
    ) {
        let origin = self.assignment_origin().is_some();
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return;
        };
        let _scope = koru_draw::inspect::scope(
            "Assignment pane",
            "column",
            root,
            scene::rect(area.x, area.y, area.w, area.h),
            |_| {},
        );
        p.measure(
            &mut self.engine,
            crate::format::lang(),
            area,
            origin,
            self.ai_focused,
        );
        let layout = p.header.layout.as_ref().unwrap();
        layout
            .frame
            .paint(&layout.tree, scene, root, &mut self.engine);
        if let Some(list) = p.list.as_mut()
            && let Some(body) = p.header.body()
        {
            list.draw(&mut self.engine, scene, root, body, &self.entity_titles);
        } else if p.session.is_some()
            && let Some(body) = p.header.body()
            && body.w > 0.
            && body.h > 0.
        {
            self.ai_chat.set_viewport(body);
            self.ai_chat.draw_with_caret_phase(
                scene,
                root,
                caret_on && self.ai_focused && p.header.focus.is_none(),
            );
        }
        scene::fill(
            scene,
            root,
            theme::p().panel_border,
            &scene::rect(area.x, area.y, 1., area.h),
        );
    }

    pub(super) fn run_assignment_control(&mut self, c: Control) -> bool {
        match c {
            Control::Thread => self.show_assignment_thread(),
            Control::Artifacts => self.show_assignment_artifacts(),
            Control::Open => self.finish_assignment_pane(true),
            Control::Close => self.close_assignment_pane(),
            Control::Origin => {
                let Some(target) = self.assignment_origin() else {
                    return false;
                };
                self.close_assignment_pane();
                self.open_document_target(target, OpenWhere::NewTab);
                true
            }
            Control::Retry => {
                let Some(p) = self.assignment_slot.current.as_mut() else {
                    return false;
                };
                if p.error.take().is_none() {
                    return false;
                }
                p.job = resolve(p.thread);
                p.header.focus = None;
                p.header.invalidate();
                true
            }
        }
    }

    pub(crate) fn assignment_pane_press(&mut self, x: f32, y: f32) -> bool {
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return false;
        };
        self.chrome_focus = None;
        p.header.focus = None;
        if let Some(c) = p.header.hit(x, y) {
            return self.run_assignment_control(c);
        }
        if p.list.is_some() {
            return self.artifact_press(false, x, y);
        }
        p.session.is_none() || !p.header.body().is_some_and(|r| r.contains(x, y))
    }

    pub(crate) fn assignment_pane_hover(&mut self, x: f32, y: f32) -> bool {
        let moved = self.artifact_hover(false, x, y);
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return false;
        };
        let hit = p.header.hit(x, y);
        std::mem::replace(&mut p.header.hot, hit) != hit || moved
    }

    pub(crate) fn assignment_pane_key(
        &mut self,
        key: &Input,
        _text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return false;
        };
        if *key == Input::Named(NamedKey::Escape) {
            if p.list.is_some() {
                return self.show_assignment_thread();
            }
            if p.session.is_some()
                && (self.ai_chat.dismiss_popovers() || self.ai_chat.dismiss_assignment_attention())
            {
                return true;
            }
            return self.close_assignment_pane();
        }
        if *key == Input::Named(NamedKey::Tab)
            && (mods == ModifiersState::empty() || mods == ModifiersState::SHIFT)
            && (p.header.focus.is_some()
                || p.session.is_none()
                || p.list.is_some()
                || !self.ai_chat.assignment_attention_open())
        {
            let mut controls: Vec<_> = p.header.controls().map(|(c, _)| Some(c)).collect();
            if p.session.is_some() {
                controls.push(None);
            }
            if mods.shift_key() {
                controls.reverse();
            }
            p.header.focus = controls
                .iter()
                .position(|c| *c == p.header.focus)
                .and_then(|i| controls.get(i + 1))
                .or_else(|| controls.first())
                .copied()
                .flatten();
            return true;
        }
        if let Some(c) = p.header.focus {
            if matches!(c, Control::Thread | Control::Artifacts)
                && matches!(
                    key,
                    Input::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight)
                )
            {
                p.header.focus = Some(if c == Control::Thread {
                    Control::Artifacts
                } else {
                    Control::Thread
                });
                return true;
            }
            if matches!(key, Input::Named(NamedKey::Enter | NamedKey::Space)) {
                return self.run_assignment_control(c);
            }
            return true;
        }
        if p.list.is_some() {
            return self.artifact_key(false, key, mods);
        }
        p.session.is_none()
    }
}
