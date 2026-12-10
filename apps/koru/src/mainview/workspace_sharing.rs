// SPDX-License-Identifier: MPL-2.0

//! Window-owned first-share confirmation, composed from existing controls.
use super::*;
use koru_draw::el::{self, El, Frame, FrameCx, Role, TextCache, boxed, col, row, text};
use koru_draw::scene;
use koru_draw::theme::{Space, metrics, roles};
use koru_i18n::{Key as Words, t};
use koru_ui::button::{ActionButton, ActionStyle};
use koru_ui::text_input::{InputStyle, TextInput};
use koru_workspaces_ui::sharing::ShareDraft;
use winit::keyboard::NamedKey;

mod invitations;
mod joins;
mod members;
#[cfg(test)]
mod tests;

const SURFACE: &str = "Workspace sharing";
/// A member row, by the member's Profile: selecting it shows what this
/// person may do to that member.
const MEMBER_SURFACE: &str = "Workspace member";
const MEMBER_BUTTON: &str = "Member action";
const MEMBER_CONFIRM: &str = "Confirm member change";
const MEMBER_CANCEL: &str = "Cancel member change";
const MEMBER_TELL: &str = "Tell the removed member";
const MEMBER_TELL_SWITCH: &str = "Tell the removed member switch";
/// Export copy and Remove copy, offered on a former member's copy.
const FORMER_COPY_BUTTON: &str = "Former copy action";
/// The two former-copy actions, as their element parts.
const FORMER_COPY_PARTS: [(&str, Words); 2] = [
    ("export-copy", Words::SharingExportCopy),
    ("remove-copy", Words::WorkspacesRemoveCopy),
];
/// Work offline / Go back online: the hand test's switch for one copy of
/// the app (W14).
const OFFLINE_BUTTON: &str = "Working offline switch";
const OFFLINE_PART: &str = "working-offline";
/// Get them first: before sharing, fetch the pictures and files the
/// workspace names whose bytes are not on this computer.
const FETCH_BUTTON: &str = "Fetch absent files";
const FETCH_PART: &str = "fetch-absent";
const INPUT: &str = "Public name input";
const CLOSE: &str = "Cancel sharing";
const ACCEPT: &str = "Confirm sharing";

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Name,
    Accept,
    Close,
}

pub(super) struct SharePanel {
    joining: Option<joins::JoinPanel>,
    instance: u64,
    workspace_name: String,
    input: TextInput,
    touched: bool,
    prefilled: bool,
    focus: Focus,
    cache: TextCache,
    frame: Option<Frame>,
    share_scroll: f32,
    share_scroll_grab: Option<f32>,
    pub(super) inviting: bool,
    invite_focus: &'static str,
    invite_copied: bool,
    invite_scroll: f32,
    invite_retained: usize,
    invite_scroll_grab: Option<f32>,
    /// The member whose actions are shown.
    selected: Option<koru_store_core::ProfileId>,
    /// The action waiting for the person's confirmation.
    confirming: Option<koru_api_client::MemberAction>,
    /// An action chosen from a collaborator's avatar menu before this panel
    /// had the sharing status: it becomes `confirming` once the status
    /// offers it, and is dropped otherwise.
    requested: Option<koru_api_client::MemberAction>,
    /// The Leave whose answer has already asked the host to recheck this
    /// member's standing, so it is asked once.
    leave_rechecked: bool,
    /// This window's sharing probe answered no, set before each draw: a
    /// `forbidden` then reads as a missing scope.
    scope_refused: bool,
    /// The window's standing for this panel's workspace says the Store
    /// stated the membership ended; refreshed on every frame.
    membership_ended: bool,
    /// The Join being reviewed names a workspace already in this device's
    /// catalog (a former member's copy), set before each Join draw.
    join_copy_present: bool,
    /// The Profile holding that copy, for a refusal that names it.
    join_copy_owner: Option<String>,
    /// When the Store is next asked how this person's work is reaching the
    /// other members, while the panel shows a shared workspace they are a
    /// member of. `None` otherwise: nothing is asked.
    delivery_due: Option<Instant>,
}

/// How often an open Share panel asks the Store about delivery.
const DELIVERY_EVERY: std::time::Duration = std::time::Duration::from_secs(2);

impl SharePanel {
    /// Whether this panel is asking the Store about delivery now: while it
    /// is, its question stands in for the delivery mark's (Q62).
    pub(super) fn asks_delivery(&self) -> bool {
        self.delivery_due.is_some()
    }
}

/// What the panel says about how this person's work is reaching the other
/// members: one line for where it stands, then one per document that does
/// not cross. Empty until the Store has answered, and outside a shared
/// workspace this person is a member of
/// ([`ShareDraft::delivery_view`](koru_workspaces_ui::sharing::ShareDraft::delivery_view)).
fn delivery_lines(draft: &ShareDraft) -> Vec<String> {
    use koru_workspaces_ui::sharing::DeliveryState as State;
    let Some(view) = draft.delivery_view() else {
        return Vec::new();
    };
    let state = match view.state {
        State::Connected => Words::SharingDeliveryConnected,
        State::Receiving => Words::SharingDeliveryReceiving,
        State::WaitingForMember => Words::SharingDeliveryWaiting,
        State::WaitingForWriter => Words::SharingDeliveryWaitingForWriter,
        State::Offline => Words::SharingDeliveryOffline,
        State::WorkingOffline => Words::SharingDeliveryWorkingOffline,
    };
    std::iter::once(words(state).to_owned())
        .chain(view.not_syncing.iter().map(|(_, title)| {
            // A document with no title reads as every untitled one does,
            // not as an empty pair of quotes.
            let title = if title.trim().is_empty() {
                words(Words::DocUntitled)
            } else {
                title.as_str()
            };
            koru_i18n::fill(
                words(Words::SharingDeliveryNotSyncing),
                &[public_text(title).as_str()],
            )
        }))
        // The document list not syncing (Q62), after the documents.
        .chain(
            view.list_not_syncing
                .then(|| words(Words::SharingDeliveryListNotSyncing).to_owned()),
        )
        .collect()
}

/// The words on the switch that takes this device offline in the panel's
/// workspace, or brings it back, when the panel offers it: once the Store
/// has answered about delivery for a member, and only while that answer is
/// online or working offline. A build that carries nothing between members
/// refuses the question, so it is never offered a switch with nothing to
/// stop; neither is a device whose transport is down.
fn offline_switch(draft: &ShareDraft) -> Option<Words> {
    draft.delivery_view()?;
    let delivery = draft.delivery.as_ref()?;
    if delivery.working_offline {
        Some(Words::SharingGoBackOnline)
    } else if delivery.online {
        Some(Words::SharingWorkOffline)
    } else {
        None
    }
}

/// What the panel says, before sharing, about the pictures and files the
/// workspace names whose bytes are not on this computer, or nothing
/// ([`ShareDraft::absent_line`]). Counts are the locale's numbers.
fn absent_line(draft: &ShareDraft) -> Option<String> {
    use koru_workspaces_ui::sharing::AbsentLine as Line;
    let count = |n: usize| koru_i18n::number::decimal(crate::format::lang(), n as u64);
    Some(match draft.absent_line()? {
        Line::Absent(1) => words(Words::SharingFilesAbsentOne).to_owned(),
        Line::Absent(n) => koru_i18n::fill(words(Words::SharingFilesAbsent), &[&count(n)]),
        Line::StillAbsent(1) => words(Words::SharingFilesStillAbsentOne).to_owned(),
        Line::StillAbsent(n) => {
            koru_i18n::fill(words(Words::SharingFilesStillAbsent), &[&count(n)])
        }
        Line::AllHere => words(Words::SharingFilesFetched).to_owned(),
    })
}

/// The accessibility id of a member row: the Profile's two halves folded.
fn member_id(profile: koru_store_core::ProfileId) -> u64 {
    let id = profile.as_uuid().as_u128();
    (id >> 64) as u64 ^ id as u64
}

fn words(key: Words) -> &'static str {
    t(crate::format::lang(), key)
}
fn public_text(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' => {
                '\u{fffd}'
            }
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect();
    format!("\u{2068}{clean}\u{2069}")
}

fn may_publish(draft: &ShareDraft) -> bool {
    use koru_api_client::SharingEligibility as E;
    draft.capable
        && !draft.busy
        && draft.status.as_ref().is_some_and(|status| {
            matches!(status.eligibility, E::Ready | E::NeedsName)
                || (status.shared
                    && !status.complete
                    && status.may_manage
                    && draft.attempt.is_some())
        })
}

/// The words for this panel's state. `scope_refused` is this window's
/// sharing probe answering no: then a `forbidden` is a missing scope, which
/// retrying cannot fix, rather than an authority still being confirmed.
///
/// `membership_ended`: the window's standing for this workspace says the
/// Store stated the membership ended (left or removed). Only then does "not
/// a member" read as "no longer shared"; a device the membership is not
/// pinned to is told it has no access, without claiming anything ended.
fn status_key(draft: &ShareDraft, scope_refused: bool, membership_ended: bool) -> Words {
    use koru_api_client::SharingEligibility as E;
    if draft.busy {
        return if draft.fetching {
            Words::SharingFetchingFiles
        } else if draft.attempt.is_some() {
            Words::SharingWorking
        } else {
            Words::SharingChecking
        };
    }
    if matches!(
        draft.status.as_ref().map(|status| status.eligibility),
        Some(E::AdmissionRecoveryRequired)
    ) {
        return Words::SharingRecovery;
    }
    if let Some(error) = draft.error {
        use koru_store_core::Code;
        return match error {
            Code::InvalidRequest => Words::SharingNameNeeded,
            Code::IdempotencyConflict | Code::ProfileIdentityConflict => {
                Words::SharingProfileChanged
            }
            Code::Forbidden if scope_refused => Words::SharingNotAllowedHere,
            Code::Forbidden | Code::ReadOnly | Code::CreationUnavailable => {
                Words::SharingAuthorityPending
            }
            Code::SharedWorkspaceUnsupported | Code::SchemaTooNew => Words::SharingUpdateNeeded,
            Code::ReadingSourceUnverified => Words::SharingReadingSourceUnverified,
            _ => Words::SharingFailed,
        };
    }
    if !draft.capable {
        return Words::SharingUpdateNeeded;
    }
    match draft.status.as_ref().map(|status| status.eligibility) {
        Some(E::Ready) => Words::SharingIdentity,
        // Resume is the sharer's own unfinished share; a member who joined
        // never has one, whatever the activation's steps say on this device.
        Some(E::Shared) => {
            if draft.finishing_own_share() {
                Words::SharingResume
            } else {
                Words::SharingShared
            }
        }
        Some(E::NeedsName) => Words::SharingNameNeeded,
        Some(E::PendingAuthority) => Words::SharingAuthorityPending,
        Some(E::CreationSealMissing | E::NotLocalOrigin) => Words::SharingSealMissing,
        Some(E::UnsupportedContent) => Words::SharingUnsupported,
        // The window's standing for an open copy, or the Store's own typed
        // refusal to this panel: either states the membership ended.
        Some(E::NotMember) if membership_ended || draft.membership_ended() => {
            Words::SharingNoLongerShared
        }
        Some(E::NotMember) => Words::SharingNotMember,
        Some(E::AdmissionRecoveryRequired) => Words::SharingRecovery,
        None => Words::SharingChecking,
    }
}

/// Whether this panel offers Export copy and Remove copy: exactly when it
/// says "No longer shared with you", the state in which the Store stated the
/// membership ended. A current member, a device the membership is not
/// pinned to and a panel still checking are offered neither; the Store
/// refuses both for anyone but the former member anyway.
fn offers_former_copy(draft: &ShareDraft, membership_ended: bool) -> bool {
    matches!(
        status_key(draft, false, membership_ended),
        Words::SharingNoLongerShared
    )
}

fn role(role: koru_api_client::MemberRole) -> Option<Words> {
    use koru_api_client::MemberRole::*;
    match role {
        Owner => Some(Words::SharingOwner),
        Admin => Some(Words::SharingAdmin),
        Editor => Some(Words::SharingEditor),
        Viewer => Some(Words::SharingViewer),
        Unknown => None,
    }
}

impl SharePanel {
    fn reveal_focus(&mut self) {
        let part = match self.focus {
            Focus::Name => "name",
            Focus::Accept => "accept",
            Focus::Close => "close",
        };
        if let Some((_, offset)) = self
            .frame
            .as_ref()
            .and_then(|frame| frame.reveal(el::Key::surface(SURFACE, part)))
        {
            self.share_scroll = offset;
        }
    }
    pub(super) fn dictation_field(&mut self) -> &mut TextInput {
        self.touched = true;
        &mut self.input
    }
    fn new(engine: &mut TextEngine, workspace_name: String) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            joining: None,
            instance: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            workspace_name,
            input: TextInput::with_text(engine, theme::role::row(), ""),
            touched: false,
            prefilled: false,
            focus: Focus::Close,
            cache: TextCache::default(),
            frame: None,
            share_scroll: 0.,
            share_scroll_grab: None,
            inviting: false,
            invite_focus: "invite-back",
            invite_copied: false,
            invite_scroll: 0.,
            invite_retained: 0,
            invite_scroll_grab: None,
            selected: None,
            confirming: None,
            requested: None,
            leave_rechecked: false,
            scope_refused: false,
            membership_ended: false,
            join_copy_present: false,
            join_copy_owner: None,
            delivery_due: None,
        }
    }

    /// Turn an avatar-menu request into the waiting confirmation once the
    /// status says what this person may do to that member: the same offer
    /// the panel would show, with the removal told by default. A request
    /// the status does not offer (the role is already held, or this person
    /// may not manage them) is dropped, and the member stays selected.
    fn settle_requested(&mut self, draft: &ShareDraft) {
        use koru_api_client::MemberAction as A;
        let Some(requested) = self.requested else {
            return;
        };
        let Some(status) = draft.status.as_ref() else {
            return;
        };
        self.requested = None;
        let Some(member) = status
            .members
            .iter()
            .find(|member| Some(member.profile) == self.selected)
        else {
            return;
        };
        self.confirming =
            members::offered(status, member)
                .into_iter()
                .find(|offer| match (offer, requested) {
                    (A::Remove { .. }, A::Remove { .. }) => true,
                    (A::ChangeRole { role, .. }, A::ChangeRole { role: wanted, .. }) => {
                        *role == wanted
                    }
                    _ => false,
                });
    }

    /// The selected member and what this person may do to them.
    fn selection(
        &self,
        draft: &ShareDraft,
    ) -> Option<(
        koru_api_client::WorkspaceMember,
        Vec<koru_api_client::MemberAction>,
    )> {
        let status = draft.status.as_ref()?;
        let member = status
            .members
            .iter()
            .find(|member| Some(member.profile) == self.selected)?;
        let offered = members::offered(status, member);
        (!offered.is_empty()).then(|| (member.clone(), offered))
    }

    fn needs_name(draft: &ShareDraft) -> bool {
        draft.needs_public_name()
    }

    fn primary(draft: &ShareDraft) -> Words {
        if invitations::may_invite(draft) {
            Words::InvitePeople
        } else if draft.fetching {
            // Dimmed while the fetch runs, and still the Share it will be.
            Words::SharingShare
        } else if draft.busy {
            Words::SharingWorking
        } else if draft.attempt.is_some() {
            Words::SharingResume
        } else if may_publish(draft) {
            Words::SharingShare
        } else if draft.shared_settled() {
            // A member who may not invite sees the shared workspace's own
            // action, dimmed, never the sharer's activation controls.
            Words::InvitePeople
        } else {
            Words::CreationRetry
        }
    }

    /// The primary action is dimmed: busy, or a settled shared workspace
    /// whose member may not invite.
    fn primary_disabled(draft: &ShareDraft) -> bool {
        draft.busy || (draft.shared_settled() && !invitations::may_invite(draft))
    }

    fn tree(&self, draft: &ShareDraft, body_height: f32) -> El {
        let key = |part| el::Key::surface(SURFACE, part);
        let mut tree = col("Sharing content")
            .gap(Space::S3)
            .child(
                text(format!(
                    "{} — {}",
                    words(Words::SharingTitle),
                    public_text(&self.workspace_name)
                ))
                .role(roles::UI)
                .wrap(),
            )
            .child(text(words(Words::SharingIdentity)).role(roles::HINT).wrap());
        let preview = draft
            .display_name
            .clone()
            .unwrap_or_else(|| self.input.value());
        if !draft.status.as_ref().is_some_and(|status| status.shared) {
            tree = tree.child(person(
                &preview,
                Some(Words::SharingPublicName),
                key("identity"),
                key("preview-avatar"),
            ));
        }
        if Self::needs_name(draft) {
            tree = tree
                .child(text(words(Words::SharingPublicName)).role(roles::HINT))
                .child(
                    boxed(INPUT)
                        .h(metrics::BUTTON_MIN)
                        .id(key("name"))
                        .semantics(Role::Group)
                        .name(Words::SharingPublicName)
                        .hit()
                        .focusable()
                        .action(el::Action::Focus)
                        .disabled(draft.busy),
                );
        }
        tree = tree
            .child(
                text(words(Words::SharingDisclosure))
                    .role(roles::HINT)
                    .wrap(),
            )
            .child(
                text(words(status_key(
                    draft,
                    self.scope_refused,
                    self.membership_ended,
                )))
                .role(roles::HINT)
                .wrap(),
            );
        for (i, line) in delivery_lines(draft).into_iter().enumerate() {
            let line = text(line).role(roles::HINT).wrap();
            tree = tree.child(if i == 0 {
                line.id(key("delivery"))
            } else {
                line
            });
        }
        let action = |name, part, label, disabled| {
            boxed(name)
                .fill()
                .h(metrics::BUTTON_MIN)
                .id(key(part))
                .semantics(Role::Button)
                .name(label)
                .hit()
                .focusable()
                .action(el::Action::Click)
                .disabled(disabled)
        };
        if let Some(label) = offline_switch(draft) {
            tree = tree.child(row("Working offline").child(action(
                OFFLINE_BUTTON,
                OFFLINE_PART,
                label,
                draft.busy,
            )));
        }
        if let Some(line) = absent_line(draft) {
            tree = tree.child(text(line).role(roles::HINT).wrap().id(key("absent-files")));
        }
        if draft.offers_fetch() {
            tree = tree.child(row("Fetch absent files row").child(action(
                FETCH_BUTTON,
                FETCH_PART,
                Words::SharingFetchFiles,
                draft.busy,
            )));
        }
        if offers_former_copy(draft, self.membership_ended) {
            let mut buttons = row("Former copy actions").gap(Space::S2);
            for (part, label) in FORMER_COPY_PARTS {
                buttons = buttons.child(action(FORMER_COPY_BUTTON, part, label, draft.busy));
            }
            tree = tree
                .child(
                    text(words(Words::SharingExportLocalAttachments))
                        .role(roles::HINT)
                        .wrap()
                        .id(key("export-copy-note")),
                )
                .child(buttons);
        }
        if let Some(status) = &draft.status {
            for member in &status.members {
                let row = person(
                    member.display_name.as_deref().unwrap_or(""),
                    role(member.role),
                    el::Key::model(member.profile.as_uuid().as_u128(), "member"),
                    el::Key::model(member.profile.as_uuid().as_u128(), "member-avatar"),
                );
                // A member this person may act on is selectable.
                tree = tree.child(if members::offered(status, member).is_empty() {
                    row
                } else {
                    row.hit()
                        .action(el::Action::Click)
                        .selected(self.selected == Some(member.profile))
                });
            }
        }
        if let Some((_, offered)) = self.selection(draft) {
            match self.confirming {
                Some(pending) => {
                    tree = tree.child(
                        text(words(members::confirmation(pending)))
                            .role(roles::HINT)
                            .wrap(),
                    );
                    // A removal: whether the removed person is told, on by
                    // default.
                    if let Some(tell) = members::tells(pending) {
                        tree = tree.child(
                            row(MEMBER_TELL)
                                .gap(Space::S2)
                                .items_center()
                                .id(key(members::TELL_PART))
                                .semantics(Role::Button)
                                .name(Words::MembersTellRemoved)
                                .selected(tell)
                                .hit()
                                .focusable()
                                .action(el::Action::Click)
                                .disabled(draft.busy)
                                .child(text(words(Words::MembersTellRemoved)).fill().wrap())
                                .child(
                                    el::leaf(MEMBER_TELL_SWITCH, members::TellSwitch(tell))
                                        .decorative(),
                                ),
                        );
                    }
                    tree = tree.child(
                        row("Member change confirmation")
                            .gap(Space::S2)
                            .child(action(
                                MEMBER_CANCEL,
                                "member-cancel",
                                Words::WorkspacesCancel,
                                draft.busy,
                            ))
                            .child(action(
                                MEMBER_CONFIRM,
                                "member-confirm",
                                members::label(pending),
                                draft.busy,
                            )),
                    );
                }
                None => {
                    let mut buttons = row("Member actions").gap(Space::S2);
                    for offer in offered {
                        buttons = buttons.child(action(
                            MEMBER_BUTTON,
                            members::part(offer),
                            members::label(offer),
                            draft.busy,
                        ));
                    }
                    tree = tree.child(buttons);
                }
            }
        }
        if let Some(answer) = draft
            .change
            .and_then(|(_, outcome)| members::answer(outcome))
        {
            tree = tree.child(
                text(words(answer))
                    .role(roles::HINT)
                    .wrap()
                    .id(key("member-answer")),
            );
        }
        col(SURFACE)
            .id(key("dialog"))
            .semantics(Role::Group)
            .name(Words::SharingTitle)
            .pad(Space::S4)
            .gap(Space::S3)
            .child(
                el::scroll_y("Sharing details")
                    .id(key("share-scroll"))
                    .max_h(el::Length::Runtime(
                        body_height,
                        "available sharing body height",
                    ))
                    .offset(self.share_scroll)
                    .scrollbar()
                    .child(tree),
            )
            .child({
                let actions = row("Sharing actions").gap(Space::S2).child(action(
                    CLOSE,
                    "close",
                    Words::WorkspacesCancel,
                    false,
                ));
                // A former member is offered Export copy and Remove copy
                // above, and nothing to retry or share here.
                if offers_former_copy(draft, self.membership_ended) {
                    actions
                } else {
                    actions.child(action(
                        ACCEPT,
                        "accept",
                        Self::primary(draft),
                        Self::primary_disabled(draft),
                    ))
                }
            })
    }

    fn draw(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        viewport: (f32, f32),
        draft: &ShareDraft,
    ) {
        if !self.prefilled
            && !self.touched
            && let Some(name) = &draft.display_name
        {
            self.input.set_text(engine, name);
            self.prefilled = true;
        }
        let pad = Space::S4.px(theme::Profile::Desktop);
        let footer = metrics::BUTTON_MIN.value + Space::S3.px(theme::Profile::Desktop) + pad * 2.;
        let body_height = (viewport.1 - pad * 2. - footer).max(1.);
        let tree = self.tree(draft, body_height);
        let preview = draft
            .display_name
            .clone()
            .unwrap_or_else(|| self.input.value());
        let w = koru_ui::prompt::KoruPrompt::<()>::WIDTH.min((viewport.0 - pad * 2.0).max(1.0));
        let provisional = tree.layout(
            engine,
            &mut self.cache,
            Rect::new(0.0, 0.0, w, viewport.1),
            FrameCx::root(),
        );
        let height = provisional
            .nodes
            .iter()
            .filter(|node| node.parent == Some(0))
            .map(|node| node.rect.y + node.rect.h)
            .fold(0.0_f32, f32::max)
            + pad;
        let panel = Rect::new(
            (viewport.0 - w) * 0.5,
            ((viewport.1 - height) * 0.5).max(Space::S2.px(theme::Profile::Desktop)),
            w,
            height.min((viewport.1 - pad).max(1.0)),
        );
        let frame = tree.layout(engine, &mut self.cache, panel, FrameCx::root());
        let max_scroll = frame
            .scrollbar(el::Key::surface(SURFACE, "share-scroll"))
            .map_or(0., |bar| bar.max_scroll);
        self.share_scroll = self.share_scroll.clamp(0., max_scroll);
        let _panel = scene::floating_panel_scope(
            canvas,
            root,
            panel.x,
            panel.y,
            panel.w,
            panel.h,
            &scene::Panel::popover(koru_ui::prompt::KoruPrompt::<()>::RADIUS),
        );
        frame.paint(&tree, canvas, root, engine);
        frame.paint_host(&tree, canvas, root, |node, canvas, root| match node.name {
            INPUT => self.input.draw(
                canvas,
                root,
                engine,
                node.rect,
                InputStyle::form(self.focus == Focus::Name && !draft.busy),
                Some(words(Words::SharingPublicName)),
                self.focus == Focus::Name && !draft.busy,
            ),
            MEMBER_BUTTON | MEMBER_CONFIRM | MEMBER_CANCEL => {
                let label = match node.name {
                    MEMBER_CANCEL => Some(Words::WorkspacesCancel),
                    MEMBER_CONFIRM => self.confirming.map(members::label),
                    _ => self.selection(draft).and_then(|(_, offered)| {
                        offered
                            .into_iter()
                            .find(|offer| {
                                node.key
                                    .is_some_and(|key| key.part == members::part(*offer))
                            })
                            .map(members::label)
                    }),
                };
                if let Some(label) = label {
                    let button = ActionButton::new(
                        words(label),
                        if node.name == MEMBER_CONFIRM {
                            ActionStyle::Primary
                        } else {
                            ActionStyle::Secondary
                        },
                        None,
                    );
                    if node.disabled {
                        button.draw_disabled(canvas, root, engine, node.rect);
                    } else {
                        button.draw(canvas, root, engine, node.rect, false);
                    }
                }
            }
            FETCH_BUTTON => {
                let button = ActionButton::new(
                    words(Words::SharingFetchFiles),
                    ActionStyle::Secondary,
                    None,
                );
                if node.disabled {
                    button.draw_disabled(canvas, root, engine, node.rect);
                } else {
                    button.draw(canvas, root, engine, node.rect, false);
                }
            }
            OFFLINE_BUTTON => {
                if let Some(label) = offline_switch(draft) {
                    let button = ActionButton::new(words(label), ActionStyle::Secondary, None);
                    if node.disabled {
                        button.draw_disabled(canvas, root, engine, node.rect);
                    } else {
                        button.draw(canvas, root, engine, node.rect, false);
                    }
                }
            }
            FORMER_COPY_BUTTON => {
                if let Some((_, label)) = FORMER_COPY_PARTS
                    .into_iter()
                    .find(|(part, _)| node.key.is_some_and(|key| key.part == *part))
                {
                    let button = ActionButton::new(words(label), ActionStyle::Secondary, None);
                    if node.disabled {
                        button.draw_disabled(canvas, root, engine, node.rect);
                    } else {
                        button.draw(canvas, root, engine, node.rect, false);
                    }
                }
            }
            CLOSE | ACCEPT => {
                let button = ActionButton::new(
                    if node.name == CLOSE {
                        words(Words::WorkspacesCancel)
                    } else {
                        words(Self::primary(draft))
                    },
                    if node.name == CLOSE {
                        ActionStyle::Secondary
                    } else {
                        ActionStyle::Primary
                    },
                    None,
                );
                if node.disabled {
                    button.draw_disabled(canvas, root, engine, node.rect);
                } else {
                    button.draw_focused(
                        canvas,
                        root,
                        engine,
                        node.rect,
                        false,
                        (node.name == CLOSE && self.focus == Focus::Close)
                            || (node.name == ACCEPT && self.focus == Focus::Accept),
                    );
                }
            }
            "Public avatar" if node.key.is_some_and(|key| key.part == "preview-avatar") => {
                draw_person(
                    canvas,
                    root,
                    engine,
                    node.rect,
                    &preview,
                    draft.icon.as_deref(),
                    draft.color.as_deref(),
                    words(Words::SharingPublicName),
                );
            }
            "Public avatar" => {
                if let Some(member) = draft.status.as_ref().and_then(|status| {
                    status.members.iter().find(|member| {
                        node.key
                            == Some(el::Key::model(
                                member.profile.as_uuid().as_u128(),
                                "member-avatar",
                            ))
                    })
                }) {
                    draw_person(
                        canvas,
                        root,
                        engine,
                        node.rect,
                        member.display_name.as_deref().unwrap_or(""),
                        member.icon.as_deref(),
                        member.color.as_deref(),
                        role(member.role).map(words).unwrap_or(""),
                    );
                }
            }
            _ => {}
        });
        self.frame = Some(frame);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_person(
    canvas: &mut Scene,
    root: Affine,
    engine: &mut TextEngine,
    rect: Rect,
    name: &str,
    icon: Option<&str>,
    color: Option<&str>,
    detail: &str,
) {
    let _ = detail;
    let clean = public_text(name);
    let clean = clean.trim_matches(['\u{2068}', '\u{2069}']);
    koru_ui::profile_picker::draw_identity(
        canvas,
        root,
        engine,
        rect,
        koru_ui::profile_picker::ProfileIdentity {
            avatar: None,
            name: clean,
            icon,
            color,
        },
        theme::role::row(),
        theme::p(),
    );
}

fn person(name: &str, detail: Option<Words>, id: el::Key, avatar: el::Key) -> El {
    row("Public identity")
        .id(id)
        .semantics(Role::Group)
        .name_text(public_text(name))
        .gap(Space::S2)
        .min_h(metrics::PROFILE_ROW_MIN)
        .child(
            boxed("Public avatar")
                .id(avatar)
                .w(metrics::WORKSPACE_TILE)
                .h(metrics::WORKSPACE_TILE),
        )
        .child(
            col("Public identity text")
                .fill()
                .child(text(public_text(name)).role(roles::ROW).truncate())
                .children(
                    detail
                        .into_iter()
                        .map(|key| text(words(key)).role(roles::HINT)),
                ),
        )
}

impl MainView {
    /// A shared workspace whose name, icon and color this person may not
    /// change: anyone's but its Owner's. Those rows are left out of its menu
    /// rather than dimmed, as a private workspace never dims them for want
    /// of permission; the Store refuses them from anyone else regardless.
    pub(super) fn appearance_not_ours(&self, workspace: WorkspaceId) -> bool {
        self.shared_workspaces
            .get(&workspace)
            .is_some_and(|role| *role != koru_api_client::MemberRole::Owner)
    }

    pub(super) fn shared_action_closed(&self, subject: &MenuSubject, action: MenuAction) -> bool {
        if self.blocked_mini_app_task_menu(subject) {
            return true;
        }
        if let MenuSubject::Workspace(workspace) = subject {
            // The name, icon and color are the Owner's to change: their
            // signed governance fact, which reaches every member.
            if matches!(action, MenuAction::Rename | MenuAction::ChangeIconAndColor) {
                return self.appearance_not_ours(*workspace);
            }
            // Delete is closed too. A current member cannot delete a shared
            // workspace (the Store refuses; they leave instead), and a former
            // member removes their copy from the Share panel, whose
            // confirmation says what removing a copy does; the generic
            // Delete confirmation would not.
            return self.shared_workspaces.contains_key(workspace)
                && matches!(
                    action,
                    MenuAction::Export
                        | MenuAction::Delete
                        | MenuAction::MoveToProfile
                        | MenuAction::MoveWorkspaceTo(_)
                );
        }
        // Nothing is deleted for good in a shared workspace (Q55): the
        // workspace bin's Empty Trash and Delete permanently are dimmed with
        // their reason rather than offered and refused. An open document's
        // own bin (rows deleted while writing) is not the workspace's list
        // and keeps both.
        if matches!(subject, MenuSubject::Trash | MenuSubject::Trashed(_))
            && matches!(
                action,
                MenuAction::EmptyTrash | MenuAction::DeletePermanently
            )
        {
            return self.shared_workspace_current && self.trashed_documents.is_some();
        }
        let document = match subject {
            MenuSubject::Tab(index) => self.tabs().get(*index).and_then(|tab| tab.document),
            MenuSubject::Document { document, .. }
            | MenuSubject::Task { document, .. }
            | MenuSubject::RunPill { document } => Some(*document),
            _ => None,
        };
        let shared_document = if matches!(
            subject,
            MenuSubject::Tab(_)
                | MenuSubject::Document { .. }
                | MenuSubject::Task { .. }
                | MenuSubject::RunPill { .. }
        ) {
            document.is_some_and(|id| {
                self.shared_documents.contains(&id)
                    || (!self.known_documents.contains(&id) && self.shared_workspace_current)
            })
        } else {
            self.shared_document_current
        };
        context_menu::closed_shared_feature(action, self.shared_workspace_current, shared_document)
    }

    fn blocked_mini_app_task_menu(&self, subject: &MenuSubject) -> bool {
        matches!(
            subject,
            MenuSubject::Task { .. } | MenuSubject::Tasks { .. }
        ) && matches!(&self.tabs().active_tab().view, TabView::MiniApp(app) if app.shared_blocked)
    }

    pub(super) fn retire_blocked_mini_app_task_menu(&mut self) -> bool {
        let blocked = self
            .menu
            .as_ref()
            .is_some_and(|menu| self.blocked_mini_app_task_menu(&menu.subject))
            || self
                .submenu
                .as_ref()
                .is_some_and(|(_, menu)| self.blocked_mini_app_task_menu(&menu.subject))
            || self
                .nested
                .as_ref()
                .is_some_and(|(_, menu)| self.blocked_mini_app_task_menu(&menu.subject));
        if blocked {
            self.menu = None;
            self.submenu = None;
            self.nested = None;
        }
        blocked
    }
    pub(super) fn sharing_paste_text(&mut self, text: &str) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            return self.join_paste(text);
        }
        if self.sharing_accepts_text() {
            let panel = self.workspace_share.as_mut().expect("checked");
            panel.touched = true;
            panel.input.begin_composition(&mut self.engine);
            panel.input.commit_composition(&mut self.engine, text);
        }
        true
    }
    pub(super) fn sharing_is_top(&self) -> bool {
        self.workspace_share.is_some() && self.blockers() == Blockers::Prompt(PromptKind::Rename)
    }
    pub(super) fn sharing_input_rect(&self) -> Option<Rect> {
        if self.workspace_share.as_ref()?.inviting {
            return None;
        }
        self.workspace_share
            .as_ref()?
            .frame
            .as_ref()?
            .rect_of(INPUT)
    }

    pub(super) fn sharing_double_click(&mut self, x: f32, y: f32) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        if let Some(rect) = panel.frame.as_ref().and_then(|frame| frame.rect_of(INPUT)) {
            panel.input.double_click(&mut self.engine, rect, x, y);
        }
        true
    }

    pub(super) fn sharing_is_target(
        &self,
        target: koru_workspace_host::accessibility::Occurrence,
    ) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        super::accessibility::instance_of(target, SURFACE).is_some_and(|id| {
            self.workspace_share
                .as_ref()
                .is_some_and(|panel| panel.instance == id)
        })
    }

    pub(super) fn sharing_semantics(
        &self,
        cx: &super::accessibility::Shell,
    ) -> Option<koru_workspace_host::accessibility::SemanticNode> {
        if !self.sharing_is_top() {
            return None;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            return self.join_semantics(cx);
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|panel| panel.inviting)
        {
            return self.invitation_semantics(cx);
        }
        use koru_workspace_host::accessibility::{ControlPart, SemanticNode};
        let panel = self.workspace_share.as_ref()?;
        let draft = self.workspace_controller.borrow().sharing.active()?.clone();
        let occurrence = |part| cx.instance(SURFACE, panel.instance, ControlPart::new(part));
        let mut children = Vec::new();
        if let Some(frame) = &panel.frame {
            for (part, label, name) in [
                ("close", Words::WorkspacesCancel, CLOSE),
                ("accept", SharePanel::primary(&draft), ACCEPT),
            ] {
                if let Some(bounds) = frame.rect_of(name) {
                    children.push(
                        SemanticNode::new(occurrence(part), accesskit::Role::Button)
                            .with_label(words(label))
                            .with_bounds(bounds)
                            .with_actions([accesskit::Action::Click, accesskit::Action::Focus])
                            .disabled(part == "accept" && SharePanel::primary_disabled(&draft)),
                    );
                }
            }
            if let Some(status) = &draft.status {
                for member in &status.members {
                    if members::offered(status, member).is_empty() {
                        continue;
                    }
                    let key = el::Key::model(member.profile.as_uuid().as_u128(), "member");
                    if let Some(bounds) = frame.node(key).map(|node| node.rect) {
                        children.push(
                            SemanticNode::new(
                                cx.instance(
                                    MEMBER_SURFACE,
                                    member_id(member.profile),
                                    ControlPart::new("member"),
                                ),
                                accesskit::Role::Button,
                            )
                            .with_label(public_text(member.display_name.as_deref().unwrap_or("")))
                            .with_bounds(bounds)
                            .with_actions([accesskit::Action::Click])
                            .with_selected(panel.selected == Some(member.profile)),
                        );
                    }
                }
            }
            let mut member_buttons: Vec<(&'static str, Words)> = Vec::new();
            if let Some((_, offered)) = panel.selection(&draft) {
                match panel.confirming {
                    Some(pending) => {
                        member_buttons.push(("member-cancel", Words::WorkspacesCancel));
                        member_buttons.push(("member-confirm", members::label(pending)));
                    }
                    None => {
                        for offer in offered {
                            member_buttons.push((members::part(offer), members::label(offer)));
                        }
                    }
                }
            }
            // A removal's choice to tell the removed person: a switch.
            if let Some(tell) = panel.confirming.and_then(members::tells)
                && panel.selection(&draft).is_some()
                && let Some(bounds) = frame
                    .node(el::Key::surface(SURFACE, members::TELL_PART))
                    .map(|node| node.rect)
            {
                children.push(
                    SemanticNode::new(occurrence(members::TELL_PART), accesskit::Role::Switch)
                        .with_label(words(Words::MembersTellRemoved))
                        .with_toggled(tell)
                        .with_bounds(bounds)
                        .with_actions([accesskit::Action::Click])
                        .disabled(draft.busy),
                );
            }
            if offers_former_copy(&draft, panel.membership_ended) {
                member_buttons.extend(FORMER_COPY_PARTS);
            }
            if let Some(label) = offline_switch(&draft) {
                member_buttons.push((OFFLINE_PART, label));
            }
            if draft.offers_fetch() {
                member_buttons.push((FETCH_PART, Words::SharingFetchFiles));
            }
            for (part, label) in member_buttons {
                if let Some(bounds) = frame
                    .node(el::Key::surface(SURFACE, part))
                    .map(|node| node.rect)
                {
                    children.push(
                        SemanticNode::new(occurrence(part), accesskit::Role::Button)
                            .with_label(words(label))
                            .with_bounds(bounds)
                            .with_actions([accesskit::Action::Click])
                            .disabled(draft.busy),
                    );
                }
            }
            if SharePanel::needs_name(&draft)
                && let Some(bounds) = frame.rect_of(INPUT)
            {
                children.push(
                    SemanticNode::new(occurrence("name"), accesskit::Role::TextInput)
                        .with_label(words(Words::SharingPublicName))
                        .with_value(panel.input.value())
                        .with_bounds(bounds)
                        .with_actions([accesskit::Action::Focus, accesskit::Action::SetValue])
                        .disabled(draft.busy),
                );
            }
        }
        let mut label = format!(
            "{} — {}. {} {}",
            words(Words::SharingTitle),
            public_text(&panel.workspace_name),
            words(Words::SharingDisclosure),
            words(status_key(
                &draft,
                self.sharing_scope_refused(),
                self.share_membership_ended()
            ))
        );
        for line in delivery_lines(&draft) {
            label.push(' ');
            label.push_str(&line);
        }
        if let Some(line) = absent_line(&draft) {
            label.push(' ');
            label.push_str(&line);
        }
        if offers_former_copy(&draft, panel.membership_ended) {
            label.push(' ');
            label.push_str(words(Words::SharingExportLocalAttachments));
        }
        if let Some(answer) = draft
            .change
            .and_then(|(_, outcome)| members::answer(outcome))
        {
            label.push(' ');
            label.push_str(words(answer));
        }
        if let Some(status) = &draft.status {
            for member in &status.members {
                label.push_str(&format!(
                    " {} — {}.",
                    public_text(member.display_name.as_deref().unwrap_or("")),
                    role(member.role).map(words).unwrap_or("")
                ));
            }
        }
        Some(
            SemanticNode::new(occurrence("dialog"), accesskit::Role::Dialog)
                .with_label(label)
                .with_bounds(
                    panel
                        .frame
                        .as_ref()
                        .and_then(|frame| frame.rect_of(SURFACE))
                        .unwrap_or(Rect::new(0.0, 0.0, cx.viewport.0, cx.viewport.1)),
                )
                .with_children(children)
                .modal(),
        )
    }

    pub(super) fn sharing_focus(
        &self,
        cx: &super::accessibility::Shell,
    ) -> Option<koru_workspace_host::accessibility::Occurrence> {
        if !self.sharing_is_top() {
            return None;
        }
        let panel = self.workspace_share.as_ref()?;
        if let Some(join) = &panel.joining {
            return Some(cx.instance(
                SURFACE,
                panel.instance,
                koru_workspace_host::accessibility::ControlPart::new(join.focus),
            ));
        }
        if panel.inviting {
            return self.invitation_focus(cx);
        }
        Some(cx.instance(
            SURFACE,
            panel.instance,
            koru_workspace_host::accessibility::ControlPart::new(match panel.focus {
                Focus::Name => "name",
                Focus::Accept => "accept",
                Focus::Close => "close",
            }),
        ))
    }

    pub(super) fn revise_sharing(&self, rev: &mut koru_workspace_host::accessibility::Revision) {
        if let Some(panel) = &self.workspace_share {
            if panel.joining.is_some() {
                self.revise_join(rev);
                return;
            }
            if panel.inviting {
                self.revise_invitation(rev);
                return;
            }
            rev.u64(panel.instance)
                .f32(panel.share_scroll)
                .u64(panel.focus as u64)
                .str(&panel.input.value())
                .u64(
                    panel
                        .frame
                        .as_ref()
                        .map_or(0, |frame| frame.nodes.len() as u64),
                );
            if let Some(draft) = self.workspace_controller.borrow().sharing.active() {
                rev.bool(draft.busy).str(words(status_key(
                    draft,
                    self.sharing_scope_refused(),
                    self.share_membership_ended(),
                )));
                for line in delivery_lines(draft) {
                    rev.str(&line);
                }
                rev.str(&absent_line(draft).unwrap_or_default())
                    .bool(draft.offers_fetch());
                rev.u64(panel.selected.map_or(0, member_id))
                    .str(panel.confirming.map_or("", members::part))
                    .bool(panel.confirming.and_then(members::tells) == Some(false))
                    .bool(offers_former_copy(draft, panel.membership_ended))
                    .str(offline_switch(draft).map_or("", words));
                if let Some(status) = &draft.status {
                    for member in &status.members {
                        rev.str(member.display_name.as_deref().unwrap_or(""));
                    }
                }
            }
        }
    }

    pub(super) fn sharing_accessibility_action(
        &mut self,
        target: koru_workspace_host::accessibility::Occurrence,
        action: accesskit::Action,
        data: Option<&accesskit::ActionData>,
    ) -> bool {
        use koru_workspace_host::accessibility::ControlPart;
        if let Some(id) = super::accessibility::instance_of(target, MEMBER_SURFACE) {
            if !self.sharing_is_top() || action != accesskit::Action::Click {
                return false;
            }
            let profile = self
                .workspace_controller
                .borrow()
                .sharing
                .active()
                .and_then(|draft| draft.status.as_ref())
                .and_then(|status| {
                    status
                        .members
                        .iter()
                        .find(|member| member_id(member.profile) == id)
                        .map(|member| member.profile.as_uuid().as_u128())
                });
            return profile.is_some_and(|profile| self.member_control("member", Some(profile)));
        }
        if !self.sharing_is_target(target) {
            return false;
        }
        for (part, _) in FORMER_COPY_PARTS {
            if target.part == ControlPart::new(part) {
                return action == accesskit::Action::Click && self.former_copy_action(part);
            }
        }
        if target.part == ControlPart::new(OFFLINE_PART) {
            return action == accesskit::Action::Click && self.working_offline_switch();
        }
        if target.part == ControlPart::new(FETCH_PART) {
            return action == accesskit::Action::Click && self.fetch_absent_files();
        }
        for part in [
            "member-make-admin",
            "member-make-editor",
            "member-make-viewer",
            "member-remove",
            "member-leave",
            "member-cancel",
            "member-confirm",
            members::TELL_PART,
        ] {
            if target.part == ControlPart::new(part) {
                return action == accesskit::Action::Click && self.member_control(part, None);
            }
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            return self.join_accessibility_action(target, action, data);
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|panel| panel.inviting)
        {
            return self.invitation_accessibility_action(target, action);
        }
        let focus = if target.part == ControlPart::new("close") {
            Focus::Close
        } else if target.part == ControlPart::new("accept") {
            Focus::Accept
        } else if target.part == ControlPart::new("name") {
            Focus::Name
        } else {
            return false;
        };
        let busy = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .is_some_and(|draft| draft.busy);
        if focus != Focus::Close && busy {
            return false;
        }
        if focus == Focus::Name
            && !self
                .workspace_controller
                .borrow()
                .sharing
                .active()
                .is_some_and(SharePanel::needs_name)
        {
            return false;
        }
        if focus == Focus::Accept
            && self
                .workspace_controller
                .borrow()
                .sharing
                .active()
                .is_some_and(|draft| draft.shared_settled() && !invitations::may_invite(draft))
        {
            return false;
        }
        if action == accesskit::Action::Focus {
            let panel = self.workspace_share.as_mut().expect("target checked");
            panel.focus = focus;
            panel.reveal_focus();
            return true;
        }
        if action == accesskit::Action::SetValue
            && focus == Focus::Name
            && let Some(accesskit::ActionData::Value(value)) = data
        {
            let panel = self.workspace_share.as_mut().expect("target checked");
            panel.touched = true;
            panel.input.set_text(&mut self.engine, value);
            return true;
        }
        if action == accesskit::Action::Click {
            match focus {
                Focus::Close => self.close_workspace_sharing(),
                Focus::Accept => self.share_primary(),
                Focus::Name => return false,
            }
            return true;
        }
        false
    }

    pub(super) fn sharing_accepts_text(&self) -> bool {
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            return self.join_accepts_text();
        }
        self.sharing_is_top()
            && self
                .workspace_share
                .as_ref()
                .is_some_and(|panel| !panel.inviting && panel.focus == Focus::Name)
            && self
                .workspace_controller
                .borrow()
                .sharing
                .active()
                .is_some_and(|draft| !draft.busy && SharePanel::needs_name(draft))
    }

    pub(super) fn sharing_mouse_move(&mut self, x: f32, y: f32) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        let accepts_text = self.sharing_accepts_text();
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        if panel.inviting {
            if let Some(grab) = panel.invite_scroll_grab
                && let Some(offset) = panel.frame.as_ref().and_then(|frame| {
                    frame.drag_offset(el::Key::surface(SURFACE, "invite-scroll"), y, grab)
                })
            {
                panel.invite_scroll = offset;
            }
            return true;
        }
        if let Some(grab) = panel.share_scroll_grab
            && let Some(offset) = panel.frame.as_ref().and_then(|frame| {
                frame.drag_offset(
                    el::Key::surface(
                        SURFACE,
                        if panel.joining.is_some() {
                            "join-scroll"
                        } else {
                            "share-scroll"
                        },
                    ),
                    y,
                    grab,
                )
            })
        {
            panel.share_scroll = offset;
            return true;
        }
        if accepts_text
            && let Some(rect) = panel.frame.as_ref().and_then(|frame| frame.rect_of(INPUT))
        {
            panel.input.drag(&mut self.engine, rect, x);
        }
        true
    }

    pub(super) fn sharing_mouse_up(&mut self) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        panel.input.release();
        panel.invite_scroll_grab = None;
        panel.share_scroll_grab = None;
        true
    }

    /// A role change or removal chosen from a collaborator's avatar menu:
    /// the Share panel opens on that member with the action waiting for the
    /// same confirmation the panel asks for itself.
    pub(super) fn manage_member_from_avatar(
        &mut self,
        action: koru_api_client::MemberAction,
    ) -> bool {
        use koru_api_client::MemberAction as A;
        let (A::ChangeRole { target, .. } | A::Remove { target, .. }) = action else {
            return false;
        };
        let Some(workspace) = self.current_workspace() else {
            return false;
        };
        self.menu = None;
        if !self.start_workspace_sharing(workspace) {
            return false;
        }
        if let Some(panel) = self.workspace_share.as_mut() {
            panel.selected = Some(target);
            panel.requested = Some(action);
        }
        true
    }

    pub(super) fn start_workspace_sharing(&mut self, id: WorkspaceId) -> bool {
        let Some(facts) = self.workspace_facts(id) else {
            return false;
        };
        let Some(profile) = facts.owner else {
            return false;
        };
        self.workspace_controller.borrow_mut().open_sharing(
            crate::manage::workspaces::catalog_workspace(id),
            crate::manage::workspaces::catalog_profile(profile),
        );
        self.workspace_share = Some(SharePanel::new(&mut self.engine, facts.name));
        self.arm_workspaces_poll();
        true
    }

    pub(super) fn sharing_scroll(&mut self, delta: MouseScrollDelta) {
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            self.join_scroll(delta);
            return;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|panel| panel.inviting)
        {
            self.invitation_scroll(delta);
            return;
        }
        let pixels = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * metrics::BUTTON_MIN.value,
            MouseScrollDelta::PixelDelta(point) => point.y as f32,
        };
        if let Some(panel) = self.workspace_share.as_mut() {
            let max = panel
                .frame
                .as_ref()
                .and_then(|frame| frame.scrollbar(el::Key::surface(SURFACE, "share-scroll")))
                .map_or(0., |bar| bar.max_scroll);
            panel.share_scroll = (panel.share_scroll - pixels).clamp(0., max);
        }
    }

    /// Whether this window's sharing probe answered no: a `forbidden` from a
    /// sharing mutation is then a missing scope, not the host's refusal.
    /// Whether the Share panel's workspace is one whose membership the
    /// Store stated ended, as the last frame saw it.
    pub(super) fn share_membership_ended(&self) -> bool {
        self.workspace_share
            .as_ref()
            .is_some_and(|panel| panel.membership_ended)
    }

    pub(super) fn sharing_scope_refused(&self) -> bool {
        self.workspace_controller.borrow().sharing_authorization()
            == koru_workspaces_ui::Authorization::Refused
    }

    pub(super) fn draw_workspace_sharing(&mut self, canvas: &mut Scene, root: Affine) {
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            self.draw_join(canvas, root);
            return;
        }
        self.refresh_invitation_context();
        self.recheck_after_leave();
        let draft = self.workspace_controller.borrow().sharing.active().cloned();
        let invite = self
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .cloned();
        let retained = self
            .workspace_controller
            .borrow()
            .invitations
            .retained_count();
        let scope_refused = self.sharing_scope_refused();
        if let (Some(panel), Some(draft)) = (self.workspace_share.as_mut(), draft) {
            panel.scope_refused = scope_refused;
            panel.settle_requested(&draft);
            if panel.inviting {
                panel.invite_retained = retained;
                if let Some(invite) = invite {
                    panel.draw_invitation(
                        canvas,
                        root,
                        &mut self.engine,
                        self.viewport,
                        &invite,
                        &draft,
                    );
                }
            } else {
                panel.draw(canvas, root, &mut self.engine, self.viewport, &draft);
            }
        }
    }

    /// While the Share panel shows a shared workspace this person is a
    /// member of, ask the Store how their work is reaching the other members:
    /// at once, then every [`DELIVERY_EVERY`]. The question goes to this
    /// window's management worker, never the drawing thread, and its answer
    /// is collected with the others; the panel is never made busy for it.
    /// Answers whether a question was asked.
    pub(super) fn maintain_delivery(&mut self, now: Instant) -> bool {
        // A member's delivery, or the one standing question for a member no
        // longer; never again once the Store said they have no standing.
        let wanted = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .is_some_and(|draft| draft.wants_delivery());
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        if !wanted || panel.joining.is_some() || panel.inviting {
            panel.delivery_due = None;
            return false;
        }
        let due = *panel.delivery_due.get_or_insert(now);
        let asked = now >= due;
        let next = if asked {
            panel.delivery_due = Some(now + DELIVERY_EVERY);
            self.workspace_controller.borrow_mut().ask_delivery();
            // Collect the answer at the ordinary poll.
            self.arm_workspaces_poll_at(now);
            now + DELIVERY_EVERY
        } else {
            due
        };
        self.workspaces_poll_due = Some(self.workspaces_poll_due.map_or(next, |d| d.min(next)));
        asked
    }

    pub(super) fn close_workspace_sharing(&mut self) {
        self.workspace_share = None;
        self.workspace_controller.borrow_mut().joins.close();
        self.workspace_controller.borrow_mut().sharing.close();
        self.workspace_controller.borrow_mut().invitations.close();
    }

    /// A member row or member action, from the pointer or accessibility.
    /// Selecting a member shows what this person may do to them; an action
    /// asks for confirmation first; confirming sends it to the Store.
    fn member_control(&mut self, part: &str, profile: Option<u128>) -> bool {
        let draft = self.workspace_controller.borrow().sharing.active().cloned();
        let Some(draft) = draft else {
            return false;
        };
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        match part {
            "member" => {
                let member = draft.status.as_ref().and_then(|status| {
                    status
                        .members
                        .iter()
                        .find(|member| Some(member.profile.as_uuid().as_u128()) == profile)
                        .filter(|member| !members::offered(status, member).is_empty())
                        .map(|member| member.profile)
                });
                let Some(member) = member else {
                    return false;
                };
                panel.selected = (panel.selected != Some(member)).then_some(member);
                panel.confirming = None;
            }
            "member-cancel" => panel.confirming = None,
            members::TELL_PART => {
                if draft.busy || !panel.confirming.as_mut().is_some_and(members::toggle_tell) {
                    return false;
                }
            }
            "member-confirm" => {
                let Some(pending) = panel.confirming.take() else {
                    return false;
                };
                if draft.busy {
                    return false;
                }
                panel.leave_rechecked = false;
                self.workspace_controller
                    .borrow_mut()
                    .change_member(pending);
                self.arm_workspaces_poll();
            }
            part => {
                let Some((_, offered)) = panel.selection(&draft) else {
                    return false;
                };
                let Some(offer) = offered
                    .into_iter()
                    .find(|offer| members::part(*offer) == part)
                else {
                    return false;
                };
                panel.confirming = Some(offer);
            }
        }
        true
    }

    /// Work offline or Go back online, from the pointer or accessibility:
    /// the Store is told, off the drawing thread, and its answer is the
    /// delivery line the panel shows next. Refused, answering `false`,
    /// unless the panel is offering the switch right now.
    fn working_offline_switch(&mut self) -> bool {
        let draft = self.workspace_controller.borrow().sharing.active().cloned();
        let Some(draft) = draft else {
            return false;
        };
        if draft.busy || offline_switch(&draft).is_none() {
            return false;
        }
        let offline = !draft
            .delivery
            .as_ref()
            .is_some_and(|delivery| delivery.working_offline);
        self.workspace_controller
            .borrow_mut()
            .set_working_offline(offline);
        self.arm_workspaces_poll();
        true
    }

    /// Get them first, from the pointer or accessibility: before sharing,
    /// the pictures and files not on this computer are fetched through the
    /// private read, off the drawing thread, and the panel then says what is
    /// still missing. Sharing never waits for it. Refused, answering `false`,
    /// unless the panel is offering it right now.
    fn fetch_absent_files(&mut self) -> bool {
        let offered = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .is_some_and(ShareDraft::offers_fetch);
        if !offered {
            return false;
        }
        self.workspace_controller.borrow_mut().fetch_absent_files();
        self.arm_workspaces_poll();
        true
    }

    /// Export copy or Remove copy on a former member's copy, from the pointer
    /// or accessibility. Both close the panel and hand the work to the paths
    /// every workspace already uses: Export to the host's export (its file
    /// dialog, and a thread that writes the bundle off the event loop), and
    /// Remove copy to the workspace controller's supervised soft delete, whose
    /// confirmation says what removing a copy does. Refused, answering
    /// `false`, unless the panel is offering them right now.
    fn former_copy_action(&mut self, part: &str) -> bool {
        let draft = self.workspace_controller.borrow().sharing.active().cloned();
        let Some(draft) = draft else {
            return false;
        };
        if draft.busy || !offers_former_copy(&draft, self.share_membership_ended()) {
            return false;
        }
        let workspace = draft.workspace;
        match part {
            "export-copy" => {
                self.close_workspace_sharing();
                self.ask_pane(koru_workspace_host::PaneRequest::ExportWorkspace(
                    WorkspaceId::from_uuid(workspace.as_uuid()),
                ))
            }
            "remove-copy" => {
                self.close_workspace_sharing();
                let carried = self
                    .workspace_controller
                    .borrow_mut()
                    .remove_copy(workspace);
                self.arm_workspaces_poll();
                carried
            }
            _ => false,
        }
    }

    /// After this member's own Leave is answered, or a change is refused
    /// because they are no longer a member, ask the host to recheck their
    /// standing once, so the copy goes read-only without waiting for a
    /// refused write.
    fn recheck_after_leave(&mut self) {
        let left = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .and_then(|draft| {
                draft
                    .change
                    .is_some_and(|(action, outcome)| {
                        members::standing_may_have_ended(action, outcome)
                    })
                    .then_some(draft.workspace)
            });
        let Some(panel) = self.workspace_share.as_mut() else {
            return;
        };
        if let Some(workspace) = left
            && !panel.leave_rechecked
        {
            panel.leave_rechecked = true;
            self.ask_pane(koru_workspace_host::PaneRequest::RecheckSharing(
                WorkspaceId::from_uuid(workspace.as_uuid()),
            ));
        }
    }

    fn share_primary(&mut self) {
        if self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .is_some_and(invitations::may_invite)
        {
            self.workspace_controller.borrow_mut().open_invitation();
            if let Some(panel) = self.workspace_share.as_mut() {
                panel.inviting = true;
                panel.invite_focus = "invite-back";
                panel.invite_scroll = 0.;
                panel.invite_copied = false;
            }
            self.arm_workspaces_poll();
            return;
        }
        let Some(panel) = &self.workspace_share else {
            return;
        };
        let name = panel.input.value();
        let publish = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .is_some_and(may_publish);
        if publish {
            self.workspace_controller.borrow_mut().accept_sharing(&name);
        } else {
            self.workspace_controller.borrow_mut().refresh_sharing();
        }
        self.arm_workspaces_poll();
    }

    pub(super) fn sharing_key(
        &mut self,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            self.join_key(key, text, mods);
            return true;
        }
        if matches!(key, Key::Named(NamedKey::PageUp | NamedKey::PageDown))
            && self
                .workspace_share
                .as_ref()
                .is_some_and(|panel| panel.inviting || panel.focus != Focus::Name)
        {
            let panel = self.workspace_share.as_ref().unwrap();
            let height = panel
                .frame
                .as_ref()
                .and_then(|frame| {
                    frame.rect_of(if panel.inviting {
                        "Invitation details"
                    } else {
                        "Sharing details"
                    })
                })
                .map_or(metrics::BUTTON_MIN.value, |rect| rect.h);
            let direction = if *key == Key::Named(NamedKey::PageDown) {
                -1.
            } else {
                1.
            };
            self.sharing_scroll(MouseScrollDelta::PixelDelta(
                winit::dpi::PhysicalPosition::new(0., f64::from(direction * height)),
            ));
            return true;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|panel| panel.inviting)
        {
            self.invitation_key(key, mods);
            return true;
        }
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        match key {
            Key::Named(NamedKey::Escape) => self.close_workspace_sharing(),
            Key::Named(NamedKey::Tab) => {
                let needs_name = self
                    .workspace_controller
                    .borrow()
                    .sharing
                    .active()
                    .is_some_and(SharePanel::needs_name);
                panel.focus = match (panel.focus, mods.shift_key()) {
                    (Focus::Close, false) | (Focus::Accept, true) if needs_name => Focus::Name,
                    (Focus::Close, false) | (Focus::Name, false) => Focus::Accept,
                    (Focus::Accept, false) | (Focus::Name, true) => Focus::Close,
                    (Focus::Close, true) => Focus::Accept,
                    (Focus::Accept, true) => Focus::Close,
                };
                panel.reveal_focus();
            }
            Key::Named(NamedKey::Enter) if panel.focus == Focus::Close => {
                self.close_workspace_sharing()
            }
            Key::Named(NamedKey::Enter) if panel.focus == Focus::Accept => self.share_primary(),
            _ if panel.focus == Focus::Name
                && !self
                    .workspace_controller
                    .borrow()
                    .sharing
                    .active()
                    .is_some_and(|draft| draft.busy) =>
            {
                panel.touched = true;
                panel.input.key(&mut self.engine, key, text, mods);
            }
            _ => {}
        }
        true
    }

    pub(super) fn sharing_mouse_down(&mut self, x: f32, y: f32) -> bool {
        if !self.sharing_is_top() {
            return false;
        }
        if self
            .workspace_share
            .as_ref()
            .is_some_and(|p| p.joining.is_some())
        {
            self.join_mouse_down(x, y);
            return true;
        }
        let Some(panel) = self.workspace_share.as_mut() else {
            return false;
        };
        panel.share_scroll_grab = None;
        panel.invite_scroll_grab = None;
        let hit = panel.frame.as_ref().and_then(|frame| frame.hit_at(x, y));
        if panel.inviting {
            if let Some(hit) = hit
                && hit.part == "invite-scroll"
            {
                if let Some(bar) = panel
                    .frame
                    .as_ref()
                    .and_then(|frame| frame.scrollbar(el::Key::surface(SURFACE, "invite-scroll")))
                {
                    let grab = bar.grab_at(x, y);
                    panel.invite_scroll_grab = Some(grab);
                    panel.invite_scroll = bar.scroll_for_pointer(y, grab);
                }
            } else if let Some(hit) = hit {
                self.invitation_action(hit.part);
            }
            return true;
        }
        match hit.map(|key| key.part) {
            Some("share-scroll") => {
                if let Some(bar) = panel
                    .frame
                    .as_ref()
                    .and_then(|frame| frame.scrollbar(el::Key::surface(SURFACE, "share-scroll")))
                {
                    let grab = bar.grab_at(x, y);
                    panel.input.release();
                    panel.share_scroll_grab = Some(grab);
                    panel.share_scroll = bar.scroll_for_pointer(y, grab);
                }
            }
            Some("close") => self.close_workspace_sharing(),
            Some("accept") => {
                panel.focus = Focus::Accept;
                self.share_primary();
            }
            Some(part @ ("export-copy" | "remove-copy")) => {
                self.former_copy_action(part);
            }
            Some(OFFLINE_PART) => {
                self.working_offline_switch();
            }
            Some(FETCH_PART) => {
                self.fetch_absent_files();
            }
            Some(part) if part == "member" || part.starts_with("member-") => {
                let profile = match hit.map(|key| key.object) {
                    Some(el::Object::Model(id)) => Some(id),
                    _ => None,
                };
                self.member_control(part, profile);
            }
            Some("name") => {
                panel.focus = Focus::Name;
                if let Some(rect) = panel.frame.as_ref().and_then(|frame| frame.rect_of(INPUT)) {
                    panel.input.click(&mut self.engine, rect, x, y);
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn refresh_shared_read_only(&mut self, workspace: &Workspace) {
        let sharing_panel = self
            .workspace_controller
            .borrow()
            .sharing
            .active()
            .map(|draft| draft.workspace);
        if let (Some(panel), Some(store_workspace)) = (self.workspace_share.as_mut(), sharing_panel)
        {
            panel.membership_ended = workspace
                .shared_in(koru_core::WorkspaceId::from_uuid(store_workspace.as_uuid()))
                .is_some_and(|shared| {
                    matches!(
                        shared.state,
                        koru_workspace::shared::SharedState::Refused { ended: true, .. }
                    )
                });
        }
        self.shared_workspace_current = workspace.shared().is_some();
        self.shared_role_current = workspace
            .shared()
            .filter(|shared| {
                !matches!(
                    shared.state,
                    koru_workspace::shared::SharedState::Refused { .. }
                )
            })
            .map(|shared| shared.role);
        self.explore
            .set_unavailable_resources(workspace.unavailable_listed_resources().collect());
        if let Some(shared) = workspace.shared()
            && let Some(id) = workspace.active_workspace()
        {
            self.shared_workspaces.insert(id, shared.role);
        }
        let listed: Vec<WorkspaceId> = self
            .pane_context
            .as_ref()
            .map(|(_, _, entries, _)| entries.iter().map(|entry| entry.id).collect())
            .unwrap_or_default();
        for id in listed {
            if let Some(shared) = workspace.shared_in(id) {
                self.shared_workspaces.insert(id, shared.role);
            }
        }
        // The Workspaces page tags a joined workspace with the role held now.
        let roles = std::mem::take(&mut self.shared_workspaces);
        self.each_tab_mut(|tab| match &mut tab.view {
            TabView::Settings(crate::settings_view::SettingsView { manage, .. }) => {
                manage.set_shared_roles(&roles)
            }
            _ => false,
        });
        self.shared_workspaces = roles;
        self.task_access.clear();
        for &id in self.shared_workspaces.keys() {
            if let Some(shared) = workspace.shared_in(id) {
                self.task_access.insert(
                    id,
                    (
                        workspace.shared_task_read_epoch(id),
                        shared.state.is_writable(),
                        matches!(
                            shared.state,
                            koru_workspace::shared::SharedState::Refused { ended: true, .. }
                        ),
                    ),
                );
            }
        }
        if let Some(id) = workspace.current()
            && let Some(shared) = workspace.shared()
        {
            self.task_access.insert(
                id,
                (
                    workspace.shared_task_read_epoch(id),
                    shared.state.is_writable(),
                    matches!(
                        shared.state,
                        koru_workspace::shared::SharedState::Refused { ended: true, .. }
                    ),
                ),
            );
        }
        let client_epoch = workspace.store_client_epoch();
        if self
            .task_client
            .as_ref()
            .is_none_or(|(observed, _)| *observed != client_epoch)
        {
            self.task_client = workspace
                .store_client()
                .map(|client| (client_epoch, client));
        }
        self.shared_document_current = {
            let tab = self.tabs_mut().active_mut();
            let document = tab.document;
            let (_, owner) = tab.workspace(workspace);
            document.map_or_else(
                || owner.shared().is_some(),
                |id| owner.shared_for_document(id).is_some(),
            )
        };
        let read_only = {
            let tab = self.tabs_mut().active_mut();
            let document = tab.document;
            let (_, owner) = tab.workspace(workspace);
            document.is_some_and(|id| {
                owner.shared_for_document(id).is_some() && !owner.may_edit_quietly(id)
            }) || owner.shared().is_some_and(|shared| {
                matches!(shared.state, koru_workspace::shared::SharedState::ReadOnly)
            })
        };
        let lost = {
            let tab = self.tabs_mut().active_mut();
            let document = tab.document;
            let (_, owner) = tab.workspace(workspace);
            let ended = |shared: &koru_workspace::shared::Shared| {
                matches!(
                    shared.state,
                    koru_workspace::shared::SharedState::Refused { ended: true, .. }
                )
            };
            // The window's own workspace too, not only the page in front: a
            // removal that arrived while Settings was in front said nothing.
            document
                .and_then(|id| owner.shared_for_document(id))
                .is_some_and(ended)
                || owner.shared().is_some_and(ended)
        };
        // Said on either edge: the page turning read-only, or the membership
        // ending. A Viewer is read-only already, so a removal that only
        // watched the first edge said nothing at all.
        let newly_read_only = read_only && !self.shared_read_only_current;
        let newly_lost = lost && !self.shared_lost_current;
        if newly_read_only || newly_lost {
            // A member who was removed, or left, reads that the workspace is
            // no longer shared with them, not merely that it is read-only.
            self.show_notice(
                words(if lost {
                    Words::SharingNoLongerShared
                } else {
                    Words::SharingReadonly
                })
                .to_owned(),
            );
        }
        self.shared_read_only_current = read_only;
        self.shared_lost_current = lost;
        let ended = self.current_workspace().filter(|_| {
            workspace.shared().is_some_and(|shared| {
                matches!(
                    shared.state,
                    koru_workspace::shared::SharedState::Refused { ended: true, .. }
                )
            })
        });
        if ended != self.shared_ended_workspace {
            self.shared_ended_workspace = ended;
            self.each_tab_mut(|tab| match &mut tab.view {
                TabView::Settings(crate::settings_view::SettingsView { manage, .. }) => {
                    manage.set_ended_workspace(ended)
                }
                _ => false,
            });
        }
        self.shared_read_only_kind = {
            let tab = self.tabs_mut().active_mut();
            let document = tab.document;
            let (_, owner) = tab.workspace(workspace);
            document
                .filter(|_| read_only)
                .and_then(|id| owner.shared_for_document(id))
                .and_then(|shared| accessibility::persistence::SharedReadOnly::of(&shared.state))
        };
        self.shared_documents.clear();
        self.known_documents.clear();
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                let document = tab.document;
                let (view, owner) = tab.workspace(workspace);
                if let Some(id) = document {
                    self.known_documents.insert(id);
                }
                if let Some(id) = document
                    && owner.shared_for_document(id).is_some()
                {
                    self.shared_documents.insert(id);
                }
                match (document, view) {
                    (Some(document), TabView::Leaf(leaf)) => {
                        leaf.set_shared_read_only(!owner.may_edit_quietly(document));
                        leaf.set_clipboard_picture_origin(
                            document,
                            koru_workspace_host::image_decode::view_scope(owner, document),
                            owner.store_client().is_some(),
                        );
                        leaf.set_image_access(
                            owner.shared_for_document(document).is_some(),
                            owner
                                .store_trouble()
                                .as_ref()
                                .is_some_and(koru_workspace::StoreTrouble::is_offline),
                        );
                    }
                    (_, TabView::MiniApp(app)) => {
                        let shared = owner.shared_in(app.workspace).is_some();
                        app.set_shared_blocked(shared);
                        if let Some(leaf) = app.leaf_mut() {
                            leaf.set_shared_read_only(shared);
                            leaf.set_image_access(shared, false);
                        }
                    }
                    (_, TabView::Ocr(reading)) => {
                        let parent = reading.file;
                        let view = koru_workspace_host::image_decode::view_scope(owner, parent);
                        let authority = owner
                            .attachment_access_epoch(parent)
                            .map(|epoch| (view, epoch));
                        reading.update_shared_reading_scope(
                            authority,
                            owner.attachment_write_basis(parent).is_some(),
                        );
                    }
                    (_, TabView::Tasks(tasks)) => {
                        let document = tasks.page_document();
                        if let Some(id) = document {
                            self.known_documents.insert(id);
                            if owner.shared_for_document(id).is_some() {
                                self.shared_documents.insert(id);
                            }
                        }
                        if let (Some(document), Some(leaf)) = (document, tasks.body_leaf_mut()) {
                            leaf.set_shared_read_only(!owner.may_edit_quietly(document));
                            leaf.set_clipboard_picture_origin(
                                document,
                                koru_workspace_host::image_decode::view_scope(owner, document),
                                owner.store_client().is_some(),
                            );
                            leaf.set_image_access(
                                owner.shared_for_document(document).is_some(),
                                owner
                                    .store_trouble()
                                    .as_ref()
                                    .is_some_and(koru_workspace::StoreTrouble::is_offline),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        self.retire_blocked_mini_app_task_menu();
    }
}

/// The words for a member action under the collaborator avatar menu's
/// *Role* flyout: a role is its own name there, not *Make …*.
pub(super) fn member_menu_label(action: koru_api_client::MemberAction) -> Words {
    members::menu_label(action)
}

/// What a collaborator's avatar menu offers on `target`, given this
/// member's own role: each role this role may give, then Remove (told by
/// default). The menu does not know `target`'s role, so it offers what the
/// acting role may ever do; the Share panel it opens checks against the
/// Store's status before anything is confirmed, and the Store decides.
pub(super) fn collaborator_offers(
    acting: Option<koru_api_client::MemberRole>,
    target: koru_store_core::ProfileId,
) -> Vec<koru_api_client::MemberAction> {
    members::collaborator_offers(acting, target)
}
