// SPDX-License-Identifier: MPL-2.0
//! A single element tree supplies the list, card, menu and recovery views.
use super::*;
use koru_ai_ui::importance;
mod history_view;
use crate::bots::{faces::FaceLeaf, view::controls::ButtonLeaf};
use Key::*;
use chrono::{Datelike, Timelike};
use koru_draw::{
    el::{
        El, ElState, FrameCx, Leaf, Length, Role, col, divider, icon, leaf, row, scroll_y, spacer,
        text,
    },
    geometry::Rect,
    icons,
    theme::{IconSize, Ink, Line, Metric, Radius, Space, Surface, roles},
};
use koru_i18n::{
    fill,
    time::{DateTimeParts, absolute},
};
use koru_time_zone::{SystemZone, ZoneRules};
use koru_ui::{
    button::ActionStyle, chip::Chip as FilterChip, el_leaves::TextInputLeaf, text_input::InputStyle,
};
use vello::{Scene, kurbo::Affine};

pub(super) const LIST: Id = Id::surface("waiting", "list");
const FACE: Metric = Metric::new("WAITING_FACE", 36.);
pub(super) fn pitch() -> f32 {
    let ui = koru_draw::theme::role::ui().metrics.line_height;
    (ui * 2.).max(56.)
}

pub(super) struct ChipLeaf {
    title: String,
    room: Option<&'static str>,
    count: Option<String>,
    selected: bool,
    face: Option<u8>,
    faces: Option<koru_chats_ui::inbox::RoomAvatar>,
    rtl: bool,
}
impl ChipLeaf {
    pub(super) fn new(c: Option<&Chip>, l: Lang, selected: bool) -> Self {
        let title = match c {
            None => t(l, QueueAll),
            Some(c) if matches!(c.filter, Filter::Chats(_)) => t(l, ChatsTitle),
            Some(c) => c.label.trim(),
        };
        Self {
            title: title.replace(['\r', '\n'], " "),
            room: c
                .filter(|c| matches!(c.filter, Filter::Room(_)))
                .map(|_| t(l, QueueRoom)),
            count: c.map(|c| number(l, c.count)),
            face: c.and_then(|c| c.avatar),
            faces: None,
            rtl: l.is_rtl(),
            selected,
        }
    }

    fn words(&self, title: &str) -> String {
        [
            self.room,
            (!title.is_empty()).then_some(title),
            self.count.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }

    // KoruChip clips an oversized line symmetrically. Reserve the room kind,
    // count and face first, then fit only the name inside the remaining slot.
    pub(super) fn fit(&self, engine: &mut TextEngine, at: Rect) -> (String, f32, Option<Rect>) {
        const MARK: f32 = 20.;
        const SLOT: f32 = MARK + 4.;
        let mut face = (self.face.is_some() || self.faces.is_some()).then(|| {
            let mut slot = FilterChip::new("", false).leading(MARK).leading_rect(at);
            if self.rtl {
                slot.x = at.x + at.w - FilterChip::PAD_X - MARK;
            }
            slot.y += (slot.h - MARK) * 0.5;
            slot.h = MARK;
            slot
        });
        // The shared leading slot is on the left. In RTL center the text
        // between equal margins and put the face at the right inset.
        if self.faces.is_some()
            && FilterChip::new(&self.words(""), false).width(engine)
                + if self.rtl { 2. * SLOT } else { SLOT }
                > at.w
        {
            // On the narrowest chip keep the Room identifier and count.
            face = None;
        }
        let leading = if face.is_some() && !self.rtl {
            SLOT
        } else {
            0.
        };
        let usable = at.w
            - if face.is_some() && self.rtl {
                2. * SLOT
            } else {
                leading
            };
        let width = |e: &mut TextEngine, s: &str| FilterChip::new(s, false).width(e);
        // Isolate an arbitrary Bot or Room name from the count. Measure the
        // fixed words with an empty isolate to include both separators.
        let mark = if self.rtl { '\u{200f}' } else { '\u{200e}' };
        let line = |s: &str| format!("{mark}{}", self.words(&format!("\u{2068}{s}\u{2069}")));
        let mut label = if self.title.is_empty() {
            self.words("")
        } else {
            line(&self.title)
        };
        if width(engine, &label) > usable {
            let remaining = usable - width(engine, &line(""));
            let title = engine.elided(&self.title, koru_draw::theme::role::row(), remaining);
            label = line(&title);
            // The elider has bounded correction for very uneven glyph widths.
            if width(engine, &label) > usable {
                label = line("…");
            }
            if title.is_empty() || width(engine, &label) > usable {
                label = self.words("");
            }
        }
        (label, leading, face)
    }
}
impl Leaf for ChipLeaf {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (0., FilterChip::H)
    }
    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        cx: &FrameCx,
        state: ElState,
    ) {
        let (label, leading, slot) = self.fit(engine, at);
        let chip = FilterChip::new(&label, self.selected).leading(leading);
        chip.draw(scene, root, engine, at, state.hovered, state.focused);
        if let (Some(faces), Some(slot)) = (&self.faces, slot) {
            faces.draw(scene, root, engine, slot, cx);
        } else if let (Some(face), Some(slot)) = (self.face, slot) {
            koru_draw::face::Face::new(face, &self.title).draw_in(
                scene,
                root,
                engine,
                slot,
                cx.palette(),
            );
        }
    }
}

fn date(l: Lang, z: &SystemZone, ms: i64) -> String {
    let d = z.wall_of(ms);
    absolute(
        l,
        DateTimeParts {
            year: d.year(),
            month: d.month() as u8,
            day: d.day() as u8,
            hour: d.hour() as u8,
            minute: d.minute() as u8,
            second: d.second() as u8,
        },
        false,
    )
}
fn across(l: Lang, name: &'static str, mut children: Vec<El>) -> El {
    if l.is_rtl() {
        children.reverse();
    }
    row(name).items_center().gap(Space::S2).children(children)
}
fn note(words: impl Into<String>) -> El {
    text(words).role(roles::META).ink(Ink::Secondary).wrap()
}
fn title(words: impl Into<String>) -> El {
    text(words).role(roles::POPOVER_HEADING).wrap()
}
fn page_title(words: impl Into<String>) -> El {
    text(words).role(roles::PAGE_TITLE).wrap()
}
fn px(space: Space) -> f32 {
    space.px(FrameCx::root().profile)
}

struct Page<'a> {
    view: &'a QueueView,
    width: f32,
    lang: Lang,
    controls: Vec<(Id, Action)>,
}

impl Page<'_> {
    fn id(&mut self, action: Action) -> Id {
        let key = self.view.key_for(action);
        self.controls.push((key, action));
        key
    }
    fn button(&mut self, a: Action, label: impl Into<String>) -> El {
        let label = label.into();
        let key = self.id(a);
        let bg = if self.view.focus == Some(a) {
            Surface::Selected
        } else if self.view.hot == Some(a) {
            Surface::Hover
        } else {
            Surface::Raised
        };
        row("Queue action")
            .id(key)
            .min_h(Metric::new("QUEUE_ACTION", 34.))
            .pad(Space::S2)
            .items_center()
            .radius(Radius::M)
            .bg(bg)
            .hit()
            .focusable()
            .action(koru_draw::el::Action::Click)
            .action(koru_draw::el::Action::Focus)
            .semantics(Role::Button)
            .name_text(label.clone())
            .child(text(label).wrap().fill())
    }

    // Compact actions take their translated width. Menus, question options and
    // other arbitrary user text retain wrapping rows.
    fn action(&mut self, a: Action, label: String) -> (El, f32) {
        let style = match a {
            Action::Tab(tab) if self.view.directory.as_ref().map(|d| d.tab) == tab => {
                ActionStyle::Primary
            }
            Action::Tab(_) => ActionStyle::Ghost,
            Action::Start
            | Action::Continue
            | Action::RetryStart
            | Action::Reply
            | Action::Copy
            | Action::Retry(_)
            | Action::Reload => ActionStyle::Primary,
            Action::Done if !self.view.draft().has_text() => ActionStyle::Primary,
            Action::Confirm | Action::Discard => ActionStyle::Destructive,
            Action::Next | Action::OpenThread | Action::Back => ActionStyle::Ghost,
            _ => ActionStyle::Secondary,
        };
        let mut button = crate::input_engine::with(|e| {
            ButtonLeaf::new(e, label.clone(), style, false, self.view.focus == Some(a))
        });
        button.width += px(Space::S3);
        let width = button.width.ceil();
        if width > self.width {
            return (
                self.button(a, label)
                    .w(Length::Runtime(self.width, "available action width")),
                self.width,
            );
        }
        let target = leaf("Queue action", button)
            .semantic()
            .id(self.id(a))
            .w(Length::Runtime(width, "measured action"))
            .h(Metric::new("QUEUE_ACTION", 32.))
            .hit()
            .focusable()
            .action(koru_draw::el::Action::Click)
            .action(koru_draw::el::Action::Focus)
            .semantics(Role::Button)
            .name_text(label);
        (target, width)
    }

    fn actions(&mut self, name: &'static str, choices: Vec<(Action, String)>) -> El {
        let mut group = col(name).gap(Space::S2);
        let mut line = vec![];
        let mut used = 0.;
        let gap = px(Space::S2);
        let flush = |mut line: Vec<El>, width: f32, available: f32, l: Lang| {
            if l.is_rtl() && available - width >= gap {
                line.push(spacer());
            }
            across(l, name, line)
        };
        for (a, label) in choices {
            let (button, w) = self.action(a, label);
            if !line.is_empty() && used + gap + w > self.width {
                group = group.child(flush(
                    std::mem::take(&mut line),
                    used,
                    self.width,
                    self.lang,
                ));
                used = 0.;
            }
            if !line.is_empty() {
                used += gap;
            }
            line.push(button);
            used += w;
        }
        if !line.is_empty() {
            group = group.child(flush(line, used, self.width, self.lang));
        }
        group
    }
    fn field(&mut self, i: usize, label: &str) -> El {
        let a = Action::Input(i);
        let focused = self.view.focus == Some(a);
        leaf(
            if self.view.directory.is_some() {
                "Thread search"
            } else {
                "Card answer"
            },
            TextInputLeaf {
                input: self.view.inputs[i].clone(),
                style: InputStyle::form(focused),
                placeholder: label.to_owned(),
                focused,
                height: 36.,
            },
        )
        .semantic()
        .id(self.id(a))
        .semantics(Role::TextInput)
        .name_text(label.to_owned())
        .hit()
        .focusable()
        .action(koru_draw::el::Action::Focus)
    }
    fn chip_label(&self, c: &Chip) -> String {
        match c.filter {
            Filter::Chats(_) => t(self.lang, ChatsTitle).to_owned(),
            Filter::Room(_) => self.room_label(&c.label),
            _ => c.label.clone(),
        }
    }
    fn chip(&mut self, c: Option<&Chip>) -> El {
        let filter = c.map(|c| c.filter);
        let a = Action::Filter(filter);
        let mut chip = ChipLeaf::new(c, self.lang, self.view.filter == filter);
        if let Some(Filter::Room(id)) = filter {
            chip.faces = self.room_faces(id, 20);
        }
        let label = chip.words(&chip.title);
        let target = leaf("Queue filter", chip).semantic().id(self.id(a));
        let target = match filter {
            None => target.w(Metric::new("QUEUE_ALL", 76.)),
            Some(Filter::Room(_)) => target.fill_weight(1.4),
            _ => target.fill(),
        };
        target
            .hit()
            .focusable()
            .action(koru_draw::el::Action::Focus)
            .action(koru_draw::el::Action::Click)
            .semantics(Role::Button)
            .name_text(label)
    }
    fn chips(&mut self) -> El {
        let v = self.view;
        let l = self.lang;
        let mut parts = vec![self.chip(None)];
        let mut active: Vec<_> = v
            .chips
            .iter()
            .filter(|c| c.count != 0 || Some(c.filter) == v.filter)
            .collect();
        let n = ((v.viewport.0.min(732.) / 150.) as usize).clamp(2, 6) - 1;
        let shown = if active.len() > n {
            (n - 1).max(usize::from(v.viewport.0 >= 335.))
        } else {
            n
        };
        if shown > 0
            && let Some(pos) = active.iter().position(|c| Some(c.filter) == v.filter)
            && pos >= shown
        {
            active.swap(shown - 1, pos);
        }
        for c in active.iter().take(shown) {
            parts.push(self.chip(Some(c)));
        }
        if active.len() > shown {
            parts.push(
                self.button(
                    Action::Overflow,
                    fill(
                        t(l, QueueMore),
                        &[&number(l, (active.len() - shown) as u64)],
                    ),
                )
                .w(Metric::new("QUEUE_OVERFLOW", 96.)),
            );
        }
        across(l, "Queue filters", parts)
    }

    fn menu(&mut self, menu: Menu) -> El {
        let v = self.view;
        let l = self.lang;
        let w = |k| t(l, k);
        let mut page = col("Waiting actions")
            .id(Id::surface("waiting", "menu"))
            .gap(Space::S2)
            .semantics(Role::Menu)
            .name(QueueActions);
        match menu {
            Menu::Importance => {
                if let Some(card) = &v.current
                    && !card.settled
                    && v.supports_importance()
                    && let Some(routine) = card.card.address.routine
                {
                    page = page.child(title(w(ImportancePrompt)));
                    for level in importance::LEVELS {
                        let action = Action::SetImportance(level);
                        let (choice, label) = importance::option(
                            l,
                            level,
                            level == card.card.address.order.level,
                            v.focus == Some(action),
                            v.hot == Some(action),
                            true,
                        );
                        page = page.child(
                            choice
                                .id(self.id(action))
                                .hit()
                                .focusable()
                                .semantics(Role::Button)
                                .action(koru_draw::el::Action::Click)
                                .action(koru_draw::el::Action::Focus)
                                .name_text(label),
                        );
                    }
                    if v.catalog
                        .iter()
                        .any(|r| r.share.routine == routine && !r.deleted)
                    {
                        page = page
                            .child(divider(Line::Divider))
                            .child(self.button(Action::Edit(routine), w(AiActivityEditRoutine)));
                    }
                }
            }
            Menu::Confirm(clear) => {
                let n = number(l, clear.count);
                let confirm = if clear.pause.is_some() {
                    w(BotsReviewClearAndPause).to_owned()
                } else {
                    fill(w(BotsReviewClearConfirm), &[&n])
                };
                return page
                    .child(title(confirm.clone()))
                    .child(note(fill(w(QueueConfirm), &[&n])))
                    .child(self.actions(
                        "Confirm clear",
                        vec![
                            (Action::Confirm, confirm),
                            (Action::Cancel, w(BotsDialogCancel).into()),
                        ],
                    ));
            }
            Menu::Chips => {
                for c in v.chips.iter().filter(|c| c.count != 0) {
                    page = page.child(self.button(
                        Action::Filter(Some(c.filter)),
                        format!("{} · {}", self.chip_label(c), number(l, c.count)),
                    ));
                }
            }
            Menu::Bot(bot) => {
                if let Some((all, shares, clear)) = &v.frozen {
                    page = page.child(self.button(
                        Action::Filter(None),
                        format!("{} · {}", w(QueueAll), number(l, *all)),
                    ));
                    for info in shares.iter().filter(|r| r.bot == bot) {
                        let s = &info.share;
                        page = page.child(self.button(
                            Action::Filter(Some(Filter::Routine(s.routine))),
                            format!("{} · {}", s.name, number(l, s.questions + s.results)),
                        ));
                    }
                    if let Some(clear) = clear {
                        page = page.child(self.button(
                            Action::Clear(*clear),
                            fill(w(BotsReviewClearAll), &[&number(l, clear.count)]),
                        ));
                    }
                } else {
                    page = page.child(note(w(BotsLoading)));
                }
            }
            Menu::Row(id) => {
                if let Some((_, shares, _)) = &v.frozen
                    && let Some(row) = v
                        .rows
                        .as_ref()
                        .and_then(|r| r.rows.iter().find(|r| r.first.order.id == id))
                    && let Some(info) = shares
                        .iter()
                        .find(|r| Some(r.share.routine) == row.first.routine)
                {
                    let s = &info.share;
                    page = page.child(title(s.name.clone()));
                    if let Some(sequence) = info.through_sequence.filter(|_| s.results > 0) {
                        let clear = Clear {
                            bot: info.bot,
                            routine: Some(s.routine),
                            sequence,
                            count: s.results,
                            pause: None,
                        };
                        page = page.child(self.button(
                            Action::Clear(clear),
                            fill(w(BotsReviewClearThese), &[&number(l, s.results)]),
                        ));
                        if !info.deleted && s.enabled {
                            page = page.child(self.button(
                                Action::Clear(Clear {
                                    pause: Some(s.revision),
                                    ..clear
                                }),
                                w(BotsReviewClearAndPause),
                            ));
                        }
                    }
                    if !info.deleted {
                        page = page
                            .child(self.button(Action::Edit(s.routine), w(AiActivityEditRoutine)))
                            .child(self.button(Action::Metrics(s.routine), w(MetricsTitle)));
                    }
                }
            }
        }
        page.child(self.button(Action::Cancel, w(BotsDialogCancel)))
    }

    fn room_label(&self, name: &str) -> String {
        let kind = t(self.lang, QueueRoom);
        if name.trim().is_empty() {
            kind.to_owned()
        } else {
            format!("{kind} · {name}")
        }
    }

    fn source(&self, a: Address) -> (String, Option<u8>) {
        let s = self.view.snapshot.as_ref();
        if a.room {
            if let Some(r) = s.and_then(|s| s.rooms.iter().find(|r| r.thread == a.thread)) {
                return (self.room_label(&r.title), None);
            }
            let label = s
                .and_then(|s| {
                    s.activity
                        .rooms
                        .iter()
                        .find(|r| r.thread.as_uuid() == a.thread)
                })
                .map(|r| r.title.clone())
                .unwrap_or_default();
            return (self.room_label(&label), None);
        }
        s.and_then(|s| s.bots.iter().find(|b| Some(b.id.as_uuid()) == a.bot))
            .map(|b| (b.config.name.clone(), Some(b.avatar())))
            .unwrap_or_else(|| (t(self.lang, BotsTitle).to_owned(), None))
    }

    fn room_faces(
        &self,
        thread: uuid::Uuid,
        size: u16,
    ) -> Option<koru_chats_ui::inbox::RoomAvatar> {
        let room = self
            .view
            .snapshot
            .as_ref()?
            .rooms
            .iter()
            .find(|r| r.thread == thread)?;
        koru_chats_ui::inbox::RoomAvatar::new(room, size)
    }

    fn avatar(&self, a: Address, name: &str, face: Option<u8>) -> El {
        if a.room
            && let Some(faces) = self.room_faces(a.thread, 36)
        {
            return leaf("Room faces", faces).decorative();
        }
        if let Some(face) = face {
            leaf("Waiting avatar", FaceLeaf::still(face, name, FACE)).decorative()
        } else {
            icon(icons::CHATS_CIRCLE, IconSize::L)
                .decorative()
                .w(FACE)
                .h(FACE)
        }
    }

    fn waiting(
        &mut self,
        a: Address,
        title: &str,
        status: String,
        draft: bool,
        z: &SystemZone,
    ) -> El {
        let (name, face) = self.source(a);
        let mark = self.avatar(a, &name, face);
        let id = a.order.id;
        let key = self.id(if draft {
            Action::Draft(id)
        } else {
            Action::View(id)
        });
        let mut source = format!("{} · {}", name, date(self.lang, z, a.order.at_ms));
        if draft {
            source = format!("{} · {name}", t(self.lang, QueueAlready));
        }
        koru_ai_ui::waiting_row(
            key,
            mark,
            title,
            &source,
            &status,
            self.lang.is_rtl(),
            draft,
        )
    }

    fn list(&mut self, rows: &Rows) -> El {
        let l = self.lang;
        let w = |k| t(l, k);
        let v = self.view;
        let z = &v.zone;
        let mut page = col("Needs you").gap(Space::S2);
        let n = total(rows.total);
        let s = v.session.borrow();
        if n == 0 {
            page = page.child(title(w(QueueNothing))).child(note(fill(
                w(QueueSession),
                &[&number(l, s.answered), &number(l, s.read)],
            )));
            if v.supports_history() {
                page = page.child(self.actions(
                    "Empty queue actions",
                    vec![
                        (Action::Return, w(QueueBackChat).into()),
                        (Action::ViewHistory, w(QueueHistory).into()),
                    ],
                ));
            }
        } else {
            if v.ended {
                page = page.child(title(fill(w(QueueRemaining), &[&number(l, n)])));
            }
            if v.first > 0 {
                page = page.child(self.button(Action::Earlier, w(QueueEarlier)));
            }
            let mut body = col("Waiting items")
                .id(Id::surface("waiting", "rows"))
                .semantics(Role::List)
                .name(AssignmentNeedsYou);
            // A fixed minimum row height and two single lines give exact
            // spacer heights without shaping text beyond the viewport.
            let pitch = pitch();
            let len = rows.rows.len();
            let visible = (v.viewport.1 / pitch).ceil() as usize + 12;
            let start = ((v.scroll / pitch) as usize)
                .saturating_sub(9)
                .min(len.saturating_sub(visible));
            let end = (start + visible).min(len);
            if start > 0 {
                body = body.child(
                    row("Earlier rows").h(Metric::new("WAITING_ABOVE", pitch * start as f32)),
                );
            }
            let mut level = None;
            for r in &rows.rows[start..end] {
                if v.supports_importance() && level != Some(r.first.order.level) {
                    let next = r.first.order.level;
                    level = Some(next);
                    let label = importance::label(l, next);
                    body = body.child(
                        title(label.clone())
                            .pad_y(Space::S2)
                            .id(Id::model(next as u128, "importance-heading"))
                            .semantics(Role::Heading)
                            .name_text(label),
                    );
                }
                let label = if r.title.is_empty()
                    || (matches!(r.first.order.id, CardId::Question(_)) && !r.preview.is_empty())
                {
                    &r.preview
                } else {
                    &r.title
                };
                let status = fill(
                    w(if r.first.order.to_read {
                        QueueRead
                    } else {
                        QueueAnswer
                    }),
                    &[&number(l, r.count)],
                );
                let line = self.waiting(r.first, label, status, false, z);
                if matches!(r.first.order.id, CardId::Result(_)) {
                    let a = Action::More(r.first.order.id);
                    let more = row("Routine actions")
                        .id(self.id(a))
                        .hit()
                        .focusable()
                        .action(koru_draw::el::Action::Click)
                        .action(koru_draw::el::Action::Focus)
                        .semantics(Role::Button)
                        .name_text(w(QueueActions).to_owned())
                        .radius(Radius::M)
                        .pad(Space::S2)
                        .bg(if v.focus == Some(a) || v.hot == Some(a) {
                            Surface::Selected
                        } else {
                            Surface::Raised
                        })
                        .child(text("…"));
                    body = body.child(across(l, "Waiting result", vec![line.fill(), more]));
                } else {
                    body = body.child(line);
                }
            }
            if end < len {
                body = body.child(
                    row("Later rows").h(Metric::new("WAITING_BELOW", pitch * (len - end) as f32)),
                );
            }
            page = page.child(body);
            if v.more {
                page = page.child(self.button(Action::MoreRows, w(QueueLater)));
            }
        }
        let mut drafts: Vec<_> = s
            .drafts
            .values()
            .filter(|(o, d)| {
                o.settled && d.has_text() && v.root.is_none_or(|b| Some(b) == o.card.address.bot)
            })
            .collect();
        drafts.sort_by_key(|(o, _)| o.card.address.order);
        if !drafts.is_empty() {
            let draft_label = format!("{} · {}", w(QueueNotSent), number(l, drafts.len() as u64));
            page = page.child(
                title(draft_label.clone())
                    .id(Id::surface("waiting", "drafts"))
                    .semantics(Role::Heading)
                    .name_text(draft_label),
            );
            for (o, _) in drafts {
                page = page.child(
                    self.waiting(
                        o.card.address,
                        o.card
                            .item
                            .question
                            .as_ref()
                            .map(|q| match &q.prompt {
                                thread::Prompt::Approval { summary, .. } => summary.as_str(),
                                thread::Prompt::Questions { questions, .. } => questions
                                    .first()
                                    .map_or(&o.card.item.name, |q| &q.question)
                                    .as_str(),
                            })
                            .unwrap_or(&o.card.item.name),
                        w(QueueViewDraft).to_owned(),
                        true,
                        z,
                    ),
                );
            }
        }
        page
    }

    fn card_header(&mut self, address: Address, name: &str) -> El {
        let (source, face) = self.source(address);
        let title = if name.trim().is_empty() {
            &source
        } else {
            name
        };
        let kind = if address.room {
            t(self.lang, QueueRoom)
        } else {
            &source
        };
        let when = date(self.lang, &self.view.zone, address.order.at_ms);
        let meta = if kind == title {
            when
        } else {
            format!("{kind} · {when}")
        };
        let label = format!("{title} · {meta}");
        let mut parts = vec![
            self.avatar(address, &source, face),
            col("Card identity")
                .fill()
                .gap(Space::S0_5)
                .child(page_title(title))
                .child(note(meta)),
        ];
        if let Some(bot) = address.bot.filter(|_| self.view.attached.is_none()) {
            let a = Action::Menu(bot);
            parts.push(
                icon(icons::CARET_DOWN, IconSize::S)
                    .decorative()
                    .ink(Ink::Secondary),
            );
            let mut header = across(self.lang, "Card heading", parts)
                .id(self.id(a))
                .hit()
                .focusable()
                .action(koru_draw::el::Action::Click)
                .action(koru_draw::el::Action::Focus)
                .semantics(Role::Button)
                .name_text(label)
                .radius(Radius::M);
            if self.view.focus == Some(a) {
                header = header.bg(Surface::Selected);
            } else if self.view.hot == Some(a) {
                header = header.bg(Surface::Hover);
            }
            header
        } else {
            across(self.lang, "Card heading", parts)
                .id(Id::surface("waiting", "card-title"))
                .semantics(Role::Heading)
                .name_text(label)
        }
    }

    fn card(&mut self, opened: &Opened) -> El {
        let v = self.view;
        let l = self.lang;
        let w = |k| t(l, k);
        let address = opened.card.address;
        let item = &opened.card.item;
        let draft = v.draft();
        let retry = v.session.borrow().retries.contains_key(&Some(opened.id()));
        let can_send = v.problem.is_none()
            && v.pending.is_none()
            && !retry
            && v.seek.is_none()
            && !opened.settled;
        let mut header = self.card_header(address, &item.name);
        if can_send
            && v.supports_importance()
            && address.bot.is_some()
            && address
                .routine
                .is_some_and(|id| !v.catalog.iter().any(|r| r.share.routine == id && r.deleted))
        {
            let label = format!("{} ⌄", importance::label(l, address.order.level));
            let (button, width) = self.action(Action::Importance, label);
            header = if self.width >= width + 180. {
                across(l, "Card with importance", vec![header.fill(), button])
            } else {
                col("Card with importance")
                    .gap(Space::S1)
                    .child(header)
                    .child(button)
            };
        }
        let mut body = col("Waiting card")
            .gap(Space::S3)
            .pad_top(Space::S3)
            .child(header);
        let mut footer = vec![];
        let pause = item.room_hop_pause.as_ref().filter(|p| {
            matches!(opened.id(), CardId::Pause{thread,target} if p.thread==thread && p.target==target)
        });
        let description = if opened.settled {
            w(QueueAlready).to_owned()
        } else if let Some(q) = &item.question {
            match &q.prompt {
                thread::Prompt::Questions { questions, .. } => questions
                    .iter()
                    .map(|q| q.question.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                thread::Prompt::Approval {
                    summary, detail, ..
                } => format!("{} {}", summary, detail.as_deref().unwrap_or_default()),
            }
        } else if let Some(pause) = pause {
            w(RoomChatPause).replace("{count}", &number(l, pause.hop_count))
        } else if let Some(failed) = &item.failed_start {
            failed.reason.clone()
        } else {
            opened.text.clone()
        };
        body = body
            .id(Id::surface("waiting", "body"))
            .semantics(Role::Group)
            .name_text(description.clone());
        if opened.settled {
            body = body.child(title(w(QueueAlready)));
            if draft.has_text() {
                for (i, f) in v.inputs.iter().enumerate() {
                    if draft.values.get(&i).is_none_or(|s| s.is_empty()) {
                        continue;
                    }
                    let secret = matches!(item.question.as_ref().map(|q|&q.prompt),Some(thread::Prompt::Questions{questions,..}) if questions.get(i).is_some_and(|q|q.secret));
                    body = body.child(
                        text(if secret {
                            "••••".to_owned()
                        } else {
                            f.borrow().value()
                        })
                        .wrap(),
                    );
                }
                if v.copying.is_none() {
                    footer.push((Action::Copy, w(AiReplyCopy).into()));
                    footer.push((Action::Discard, w(QueueDiscard).into()));
                }
            }
        } else if let Some(q) = item.question.as_ref() {
            if let Some(peer) = &q.peer
                && peer != &item.name
            {
                body = body.child(note(peer.clone()));
            }
            let available = actions::answerable(q);
            if !available {
                body = body.child(note(w(QueueUnavailable)));
            }
            let can_send = can_send && available;
            match &q.prompt {
                thread::Prompt::Approval {
                    summary,
                    detail,
                    choices,
                } => {
                    body = body.child(title(summary.clone()));
                    if let Some(detail) = detail {
                        body = body.child(text(detail.clone()).wrap());
                    }
                    if can_send {
                        if choices.is_empty() {
                            footer.push((Action::Decide(0), w(AiToolApprove).into()));
                            footer.push((Action::Decide(1), w(AiAgentReject).into()));
                        } else {
                            for (i, c) in choices.iter().enumerate() {
                                footer.push((Action::Decide(i), c.label.clone()));
                            }
                        }
                    }
                }
                thread::Prompt::Questions { questions, .. } => {
                    for (i, q) in questions.iter().enumerate() {
                        if !q.header.is_empty() {
                            body = body.child(note(q.header.clone()));
                        }
                        body = body.child(title(q.question.clone()));
                        if can_send && !q.secret {
                            for (j, o) in q.options.iter().enumerate() {
                                let label = if draft.options.get(&i) == Some(&j) {
                                    format!("✓ {}", o.label)
                                } else {
                                    o.label.clone()
                                };
                                body = body.child(self.button(Action::Option(i, j), label));
                            }
                        }
                        if q.takes_text() && can_send {
                            body = body.child(self.field(i, &q.question));
                        }
                    }
                    if can_send && v.request_action(Action::Reply).is_some() {
                        footer.push((Action::Reply, w(AiComposerSend).into()));
                    }
                }
            }
        } else if let Some(failed) = &item.failed_start {
            body = body.child(text(failed.reason.clone()).wrap());
            if can_send {
                footer.push((Action::RetryStart, w(BotsRetry).into()));
                footer.push((Action::Stop, w(AiComposerStop).into()));
            }
        } else if matches!(opened.id(), CardId::Pause { .. }) {
            body = body.child(text(description).wrap());
            if can_send {
                let label = pause.map_or_else(
                    || w(Continue).to_owned(),
                    |p| w(RoomChatContinue).replace("{count}", &number(l, p.hop_limit)),
                );
                footer.push((Action::Continue, label));
                footer.push((Action::Stop, w(RoomChatStop).into()));
            }
        } else {
            body = body.child(text(opened.text.clone()).wrap());
            if let Some(c) = &item.shown_card {
                body = body.child(title(c.title.clone()));
                if let Some(context) = &c.body {
                    body = body.child(text(context.clone()).wrap());
                }
                for d in &c.documents {
                    body =
                        body.child(self.button(Action::OpenDocument(d.document), d.label.clone()));
                }
                if let Some(d) = &c.draft {
                    body = body.child(text(d.text.clone()).wrap());
                    if can_send && d.editable {
                        body = body.child(self.button(Action::UseDraft, w(BotsReviewEditDraft)));
                    }
                }
                if can_send {
                    for (i, a) in c.actions.iter().enumerate() {
                        body = body.child(self.button(Action::Decide(i), a.label.clone()));
                    }
                }
            }
            if can_send {
                footer.push((Action::Done, w(BotsReviewOk).into()));
                if item.revision > 0 {
                    footer.push((Action::Run, w(BotsReviewRunAgain).into()));
                }
            }
        }
        if v.attached.is_none() && v.seek.is_none() && v.problem.is_none() {
            footer.push((Action::Next, w(QueueNext).into()));
        }
        let result = matches!(opened.id(), CardId::Result(_)) && can_send;
        if result {
            footer.push((Action::Save, w(BotsSave).into()));
        }
        if v.attached.is_none() && address.bot.is_some() && !address.room {
            footer.push((Action::OpenThread, w(BotsReviewBackToThread).into()));
        }
        if !footer.is_empty() {
            body = body
                .child(divider(Line::Divider))
                .child(self.actions("Card actions", footer));
        }
        if result {
            let field = self.field(0, w(AiReplyReply));
            if draft.has_text() {
                let (send, width) = self.action(Action::Reply, w(AiComposerSend).into());
                body = body.child(if width + 150. <= self.width {
                    across(l, "Reply composer", vec![field.fill(), send])
                } else {
                    col("Reply composer")
                        .gap(Space::S2)
                        .child(field)
                        .child(send)
                });
            } else {
                body = body.child(field);
            }
        }
        body
    }
    fn count(&self, rows: &Rows) -> Count {
        let v = self.view;
        let Some(waiting) = v.snapshot.as_ref().and_then(|s| s.waiting.as_ref()) else {
            return rows.total;
        };
        match v.root {
            Some(id) => waiting
                .groups
                .iter()
                .find(|g| g.bot == Some(id))
                .map_or(rows.total, |g| g.count),
            None => waiting.total,
        }
    }
    fn list_header(&mut self, count: Count, start: bool) -> El {
        let l = self.lang;
        let name = self
            .view
            .root
            .and_then(|id| {
                self.view
                    .snapshot
                    .as_ref()?
                    .bots
                    .iter()
                    .find(|b| b.id.as_uuid() == id)
            })
            .map(|bot| bot.config.name.as_str())
            .unwrap_or_else(|| t(l, QueueAllThreads));
        let heading = page_title(name)
            .id(Id::surface("waiting", "title"))
            .semantics(Role::Heading)
            .name_text(name.to_owned());
        let mut page = col("Queue heading").gap(Space::S3);
        if start {
            let (go, width) = self.action(Action::Start, t(l, QueueGo).into());
            if self.width >= width + 205. {
                page = page.child(across(l, "Review queue", vec![heading.fill(), go]));
            } else {
                page = page.child(heading).child(go);
            }
        } else {
            page = page.child(heading);
        }
        let label = format!("{} · {}", t(l, AssignmentNeedsYou), number(l, total(count)));
        let tab = if let Some(progress) = self.view.progress().filter(|_| self.view.seek.is_none())
        {
            let tabs = self.actions(
                "Thread tabs",
                vec![
                    (Action::Tab(None), label),
                    (
                        Action::Tab(Some(threads::Tab::InProgress)),
                        format!(
                            "{} · {}",
                            t(l, ThreadProgress),
                            number(l, progress.in_progress)
                        ),
                    ),
                    (Action::Tab(Some(threads::Tab::All)), t(l, QueueAll).into()),
                ],
            );
            if self.view.directory.is_some() || total(count) == 0 {
                return page.child(tabs);
            }
            return page.child(tabs).child(note(format!(
                "{} · {}",
                fill(t(l, QueueAnswer), &[&number(l, count.to_answer)]),
                fill(t(l, QueueRead), &[&number(l, count.to_read)])
            )));
        } else {
            title(label.clone())
                .id(Id::surface("waiting", "heading"))
                .semantics(Role::Heading)
                .name_text(label)
        };
        if total(count) == 0 {
            return page.child(tab);
        }
        let split = note(format!(
            "{} · {}",
            fill(t(l, QueueAnswer), &[&number(l, count.to_answer)]),
            fill(t(l, QueueRead), &[&number(l, count.to_read)])
        ));
        if self.width >= 460. {
            page.child(across(l, "Waiting counts", vec![tab.fill(), split]))
        } else {
            page.child(col("Waiting counts").gap(Space::S1).child(tab).child(split))
        }
    }
    fn threads(&mut self, d: &directory::Directory) -> El {
        let l = self.lang;
        let v = self.view;
        let count = v.snapshot.as_ref().and_then(|s| s.waiting.as_ref()).map_or(
            Count {
                to_answer: 0,
                to_read: 0,
            },
            |r| r.total,
        );
        let mut body = col("Workspace threads")
            .gap(Space::S2)
            .child(self.list_header(count, false))
            .child(self.field(0, t(l, ThreadSearch)));
        if let Some(page) = &d.page {
            if page.items.is_empty() {
                body = body.child(note(t(
                    l,
                    if d.tab == threads::Tab::InProgress
                        && v.inputs[0].borrow().raw_text().trim().is_empty()
                    {
                        ThreadIdle
                    } else {
                        ThreadNone
                    },
                )));
            }
            for item in &page.items {
                let bot = v
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.bots.iter().find(|b| Some(b.id.as_uuid()) == item.bot));
                let face = if item.room {
                    self.room_faces(item.thread, 36)
                        .map(|faces| leaf("Room faces", faces).decorative())
                } else {
                    bot.map(|b| {
                        leaf(
                            "Thread Bot",
                            FaceLeaf::still(b.avatar(), &b.config.name, FACE),
                        )
                        .decorative()
                    })
                };
                let title =
                    if item.title.trim().is_empty() || item.title == koru_ai_core::NEW_CHAT_TITLE {
                        t(
                            l,
                            if item.kind == "main" {
                                ThreadMain
                            } else {
                                ChatsNew
                            },
                        )
                    } else {
                        &item.title
                    };
                let time = if item.activity_ms > 0 {
                    date(l, &v.zone, item.activity_ms)
                } else {
                    String::new()
                };
                body = body.child(
                    koru_chats_ui::inbox::ThreadRow {
                        key: self.id(Action::Conversation(item.thread)),
                        lang: l,
                        title,
                        source: bot.map(|b| b.config.name.as_str()),
                        time: &time,
                        activity: Some(item),
                        selected: false,
                        unread: crate::mainview::thread_unread(item, false),
                    }
                    .element(face, None),
                );
            }
            if page.next.is_some() && !v.reading && !v.dirty {
                body = body.child(self.button(Action::MoreThreads, t(l, BotsMoreConversations)));
            }
        }
        if v.problem.is_none() && (d.page.is_none() || v.reading) {
            body = body.child(note(t(l, BotsLoading)));
        }
        body
    }
    fn tree(&mut self) -> El {
        let v = self.view;
        let l = self.lang;
        let w = |k| t(l, k);
        let mut page = col("Queue column")
            .gap(Space::S3)
            .w(Length::Runtime(self.width, "queue reading width"));
        if let Some(problem) = v.problem {
            page = page
                .child(title(w(match problem {
                    Problem::Offline => BotsQueueOffline,
                    Problem::Update => BotsUpdateRequired,
                    Problem::Denied => BotsNoAccess,
                    Problem::Older => BotsQueueRestart,
                })))
                .child(self.actions(
                    "Retry connection",
                    vec![(Action::Reload, w(BotsRetry).into())],
                ));
            if problem != Problem::Offline {
                return page;
            }
        }
        if let Some(d) = &v.directory {
            return page.child(self.threads(d));
        }
        if let Some(history) = &v.history {
            return page.child(self.history(history));
        }
        if let Some(menu) = v.menu {
            return page.child(self.menu(menu));
        }
        if v.attached.is_none() && (v.current.is_some() || v.filter.is_some()) {
            let (back, _) = self.action(Action::Back, w(Back).into());
            if v.current.is_some()
                && let Some(rows) = &v.rows
            {
                let count = self.count(rows);
                let label = format!("{} · {}", w(AssignmentNeedsYou), number(l, total(count)));
                page = page.child(across(
                    l,
                    "Card navigation",
                    vec![
                        back,
                        note(label.clone())
                            .fill()
                            .id(Id::surface("waiting", "heading"))
                            .semantics(Role::Heading)
                            .name_text(label),
                    ],
                ));
            } else {
                page = page.child(back);
            }
        }
        if let Some(ask) = v.notice {
            page = page.child(note(w(ask)));
        }
        let retry_id = {
            let s = v.session.borrow();
            if let Some(id) = v.id()
                && let Some(p) = s.retries.get(&Some(id))
            {
                Some(p.id)
            } else if v.attached.is_none() {
                s.retries.get(&None).map(|p| p.id)
            } else {
                None
            }
        };
        if let Some(id) = retry_id
            && v.pending.is_none()
            && v.problem.is_none()
        {
            page = page.child(self.actions(
                "Retry request",
                vec![(Action::Retry(id), w(BotsRetry).into())],
            ));
        }
        if let Some((name, count)) = &v.transition {
            let mut s = if *count == 0 {
                fill(w(QueueFinished), &[name])
            } else {
                fill(w(QueueLeft), &[&number(l, *count), name])
            };
            if let Some(next) = v.chips.iter().find(|c| Some(c.filter) == v.filter) {
                s.push(' ');
                s.push_str(&fill(w(QueueUpNext), &[&self.chip_label(next)]));
            }
            page = page.child(note(s));
        }
        if v.attached.is_none()
            && let Some(rows) = v.rows.as_ref()
        {
            let count = self.count(rows);
            if v.current.is_none() {
                let start = v.seek.is_none() && v.problem.is_none() && total(rows.total) > 0;
                page = page.child(self.list_header(count, start));
            }
            if total(count) > 0 {
                page = page.child(self.chips());
            }
            if v.current.is_none() && v.seek.is_none() && v.problem.is_none() {
                page = page.child(self.list(rows));
            }
        }
        if let Some(c) = &v.current {
            page = page.child(self.card(c));
        }
        if v.seek.is_some() || (v.rows.is_none() && v.current.is_none()) || v.pending.is_some() {
            page = page.child(note(w(BotsLoading)));
        }
        page
    }
}

impl QueueView {
    pub(super) fn elements(&self, lang: Lang) -> (El, Vec<(Id, Action)>) {
        let padding = if self.viewport.0 < 600. {
            Space::S2
        } else {
            Space::S4
        };
        let mut page = Page {
            view: self,
            lang,
            width: (self.viewport.0 - 2. * px(padding)).clamp(0., 700.),
            controls: vec![],
        };
        let tree = scroll_y("All threads")
            .id(LIST)
            .scrollbar()
            .offset(self.scroll)
            .fill()
            .items_center()
            .pad(padding)
            .child(page.tree());
        (tree, page.controls)
    }
}
