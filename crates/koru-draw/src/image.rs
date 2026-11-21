// SPDX-License-Identifier: MPL-2.0

//! A cache of decoded images keyed by blob hash.
//!
//! Bytes never enter the CRDT ([ADR-12](../../../docs/decisions/README.md)): a node
//! holds only a hash, and the bytes live in the blob store. Decoding those bytes
//! into pixels is expensive and has nothing to do with the document, so it lives
//! in the shell — which owns the disk — and the result lands here. Views read
//! this cache at draw time to paint an image row, falling back to a placeholder
//! when a hash is not yet decoded (a remote image whose bytes have not arrived,
//! or one that failed to decode).
//!
//! Beside the pixels sits one fact about the bytes that are *not* here yet:
//! `pending` names the devices a parked hydration is waiting on, so the
//! placeholder can say "waiting for Pixel 8" rather than "the device holding
//! it". It is display data the shell owns — the network knows it, the view only
//! reads it, and `insert` clears it the moment the pixels arrive.
//!
//! ## Keyed by hash, scoped by association
//!
//! Bytes now live once per store root and the workspace's own record is the
//! permission to read them, so *"the pixels are here"* and *"this workspace may
//! see them"* are two different facts. Both are kept:
//!
//! - `pixels` holds every image decoded this session, by hash — decoding is the
//!   expensive half and the bytes are the same bytes whoever asks;
//! - `authorized` remembers, per hash, every workspace a read has *already been
//!   proved for*. A read that returned bytes is that proof; the shell never
//!   asserts one it did not perform.
//!
//! [`scope`](ImageCache::scope) says which workspace's associations govern the
//! frame being drawn, and every read below is filtered through it — so a hash
//! referenced by a node in a workspace that holds no record of it draws as
//! missing, even though the object is on this disk and decoded in memory.
//!
//! Before, changing workspace emptied the cache outright, because there was
//! nothing here that could tell the two facts apart. Emptying it meant reading
//! and decoding every picture again on the way back, on the thread that has to
//! stay responsive. Now the pixels survive and the *permission* moves, so a
//! picture shared by two workspaces is decoded once rather than once per
//! switch.
//!
//! Shared previews retain bounded masters and display mips across panes,
//! keyed by the exact shared resource. Private previews keep their existing
//! cache policy.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peniko::{Blob, ImageAlphaType, ImageBrush, ImageData, ImageFormat};

/// A workspace id as a plain integer, so this crate stays free of the store's
/// types. See [`ImageCache::UNSCOPED`] for the one value that is not one.
pub type Scope = u128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageViewScope {
    Private(Scope),
    Shared {
        workspace: Scope,
        document: u128,
        genesis: [u8; 64],
    },
    /// Distinct retained-copy permission. Neither member reads nor private
    /// cache entries can satisfy this exact epoch.
    OwnCopy {
        workspace: Scope,
        document: u128,
        genesis: [u8; 64],
        access_epoch: u64,
    },
    Hidden,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PictureTransferAction {
    Show,
    Save,
    Retry,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PictureTransferIntent {
    pub scope: ImageViewScope,
    pub hash: String,
    pub action: PictureTransferAction,
}

impl PictureTransferAction {
    pub fn label(self, lang: koru_i18n::Lang) -> &'static str {
        use koru_i18n::Key;
        koru_i18n::t(
            lang,
            match self {
                Self::Show => Key::ImageAttachmentShow,
                Self::Save => Key::ImageAttachmentSave,
                Self::Retry => Key::TryAgain,
            },
        )
    }
}

impl ImageViewScope {
    pub fn attachment_pixels(self) -> bool {
        matches!(self, Self::Shared { .. } | Self::OwnCopy { .. })
    }
}

impl Default for ImageViewScope {
    fn default() -> Self {
        Self::Private(ImageCache::UNSCOPED)
    }
}

const MASTER_COUNT: usize = 512;
const SHARED_BYTES: usize = 384 * 1024 * 1024;
const VISIBLE_GRACE: Duration = Duration::from_millis(500);
const DEMAND_LIMIT: usize = 128;
#[cfg(test)]
const SHARED_HOLD_LIMIT: usize = u128::BITS as usize;

struct SharedImage {
    brush: Arc<ImageBrush>,
    mip: Option<Arc<ImageBrush>>,
    used: Mutex<Instant>,
    bytes: usize,
}

struct SharedHold {
    reason: &'static str,
    retry_cost: Option<usize>,
    transfer_bytes: Option<u64>,
    slot: u8,
}

#[derive(Default)]
struct PreviewPaint {
    current: Option<u64>,
    occupied: u128,
    // One bit per bounded hold slot, per open window. Closing a window or
    // starting its next paint releases its pins.
    windows: HashMap<u64, PreviewWindow>,
}

#[derive(Default)]
struct PreviewWindow {
    pins: u128,
    // Bounded visible misses, used to pin their eventual completion to the
    // windows that actually drew them during their most recent paint.
    missing: HashSet<(ImageViewScope, String)>,
}

impl PreviewPaint {
    fn current(&mut self) -> Option<&mut PreviewWindow> {
        Some(self.windows.entry(self.current?).or_default())
    }

    fn pinned(&self) -> u128 {
        self.windows
            .values()
            .fold(0, |all, window| all | window.pins)
    }

    fn forget(&mut self, slot: u8) {
        self.occupied &= !(1 << slot);
        for window in self.windows.values_mut() {
            window.pins &= !(1 << slot);
        }
    }
}

#[derive(Default)]
struct Demands {
    queue: VecDeque<(ImageViewScope, String)>,
    keys: HashSet<(ImageViewScope, String)>,
    check_room: VecDeque<((ImageViewScope, String), Instant)>,
}

/// Decoded images by blob hash, plus what is known about the ones still
/// missing. Filled by the shell once a blob is decoded; read by views at draw
/// time.
#[derive(Default)]
pub struct ImageCache {
    pixels: HashMap<String, Arc<ImageBrush>>,
    /// Display-sized mips, keyed by (hash, quantised larger axis). Filled
    /// lazily by [`scaled`](Self::scaled); the master stays in `pixels`.
    mips: Mutex<HashMap<(String, u32), Arc<ImageBrush>>>,
    /// Display names of the devices a parked hydration waits on, by hash.
    pending: HashMap<String, Vec<String>>,
    /// **Why blob transfer is holding this hash**, by hash — the blob
    /// engine's own stable code, exactly as the Store answered it.
    ///
    /// Display data the shell owns, like `pending` beside it, and a *code*
    /// rather than a sentence: this crate has no locale and no business
    /// owning words. The placeholder branches on it.
    ///
    /// Before this existed the placeholder had one sentence for every
    /// reason — rung 1's *"waiting for a device with this image to come
    /// online"* — so a Workspace this device had never been switched on for
    /// sent a person to restart hardware they did not need (D259).
    holds: HashMap<String, String>,
    /// Every workspace a read of this hash has actually succeeded for.
    ///
    /// **A record of proof, never a claim.** The shell writes a scope here
    /// only after a read returned those bytes for it.
    authorized: HashMap<String, HashSet<Scope>>,
    /// Whose associations govern what may be drawn right now.
    scope: Mutex<ImageViewScope>,
    shared_pixels: HashMap<ImageViewScope, HashMap<String, SharedImage>>,
    shared_holds: HashMap<ImageViewScope, HashMap<String, SharedHold>>,
    preview_paint: Mutex<PreviewPaint>,
    demands: Mutex<Demands>,
    demand_private: bool,
    shared_bytes: usize,
    shared_count: usize,
}

impl ImageCache {
    /// For a cache whose keys are not blob hashes at all — the feedback
    /// screenshot strip, say — where there is no workspace to be associated
    /// with. Zero is not a v4 UUID, so it can never collide with a real
    /// workspace id.
    pub const UNSCOPED: Scope = 0;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_workspace() -> Self {
        Self {
            demand_private: true,
            ..Self::default()
        }
    }

    /// Record a decoded image under its hash, and that `scope` was allowed to
    /// read it.
    ///
    /// Idempotent for the pixels — the same hash decodes to the same pixels, so
    /// re-inserting is a no-op — and additive for the association, because a
    /// second workspace reading the same picture is a second fact, not a
    /// correction of the first. Pixels arriving ends any pending wait: the
    /// placeholder is done with its names.
    pub fn insert(&mut self, scope: Scope, hash: &str, brush: ImageBrush) {
        self.pending.remove(hash);
        // The pixels are here: nothing is holding this any more, and a
        // placeholder is not what anybody is about to draw.
        self.holds.remove(hash);
        self.authorized
            .entry(hash.to_string())
            .or_default()
            .insert(scope);
        self.pixels
            .entry(hash.to_string())
            .or_insert_with(|| Arc::new(brush));
    }

    /// Point every read below at one workspace's associations.
    ///
    /// **Nothing is discarded.** The permission moves, not the pixels, which
    /// is the whole reason switching between two tabs of different workspaces
    /// no longer re-decodes a picture they both show.
    ///
    /// The shell sets this on every frame from the active document's
    /// workspace, so there is no window in which the cache answers for a
    /// workspace that is no longer the one being drawn.
    pub fn set_scope(&mut self, scope: Scope) {
        self.set_view_scope(ImageViewScope::Private(scope));
    }

    pub fn set_view_scope(&mut self, scope: ImageViewScope) {
        let old = std::mem::replace(
            self.scope.get_mut().unwrap_or_else(|p| p.into_inner()),
            scope,
        );
        if old != scope {
            self.pending.clear();
            self.holds.clear();
        }
    }

    pub fn view_scope(&self) -> ImageViewScope {
        *self.scope.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Paint a pane using its own authority even if another pane has focus.
    pub fn in_view_scope(&self, scope: ImageViewScope) -> impl Drop + '_ {
        struct Restore<'a>(&'a Mutex<ImageViewScope>, ImageViewScope);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(|p| p.into_inner()) = self.1;
            }
        }
        let mut current = self.scope.lock().unwrap_or_else(|p| p.into_inner());
        Restore(&self.scope, std::mem::replace(&mut *current, scope))
    }

    /// Start one paint pass spanning all panes in a window.
    pub fn begin_preview_frame(&self, window: u64) {
        let mut paint = self.preview_paint.lock().unwrap_or_else(|p| p.into_inner());
        paint.current = Some(window);
        paint.windows.remove(&window);
    }

    pub fn forget_preview_window(&mut self, window: u64) -> bool {
        let paint = self
            .preview_paint
            .get_mut()
            .unwrap_or_else(|p| p.into_inner());
        let released = paint
            .windows
            .remove(&window)
            .is_some_and(|window| window.pins != 0);
        if paint.current == Some(window) {
            paint.current = None;
        }
        released
    }

    /// Stage only visible demand, coalesced across frames and bounded before
    /// the host can turn it into a Store request.
    fn demand(&self, scope: ImageViewScope, hash: &str) {
        let hold = self
            .shared_holds
            .get(&scope)
            .and_then(|holds| holds.get(hash));
        if scope.attachment_pixels() {
            let mut paint = self.preview_paint.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(window) = paint.current() {
                if let Some(hold) = hold {
                    window.pins |= 1 << hold.slot;
                } else if window.missing.len() < DEMAND_LIMIT {
                    window.missing.insert((scope, hash.to_owned()));
                }
            }
        }
        if hold.is_some_and(|hold| hold.retry_cost.is_none()) {
            return;
        }
        let now = Instant::now();
        let waits_for_room = hold
            .and_then(|hold| hold.retry_cost)
            .is_some_and(|cost| !self.shared_room(cost, now));
        let mut pending = self.demands.lock().unwrap_or_else(|p| p.into_inner());
        let key = (scope, hash.to_owned());
        if waits_for_room {
            if pending.check_room.len() < DEMAND_LIMIT
                && !pending
                    .check_room
                    .iter()
                    .any(|(waiting, _)| waiting == &key)
            {
                pending.check_room.push_back((key, now + VISIBLE_GRACE));
            }
        } else if pending.queue.len() < DEMAND_LIMIT && pending.keys.insert(key.clone()) {
            pending.queue.push_back(key);
        }
    }

    fn memo_has_room(&self) -> bool {
        let paint = self.preview_paint.lock().unwrap_or_else(|p| p.into_inner());
        paint.occupied != u128::MAX || paint.pinned() != u128::MAX
    }

    pub fn has_shared_hold(&self, scope: ImageViewScope, hash: &str) -> bool {
        self.shared_holds
            .get(&scope)
            .is_some_and(|group| group.contains_key(hash))
    }

    pub fn needs_preview(&self, scope: ImageViewScope, hash: &str) -> bool {
        self.needs_preview_at(scope, hash, Instant::now())
    }

    fn needs_preview_at(&self, scope: ImageViewScope, hash: &str, now: Instant) -> bool {
        match scope {
            ImageViewScope::Shared { .. } | ImageViewScope::OwnCopy { .. } => {
                (self.has_shared_hold(scope, hash) || self.memo_has_room())
                    && !self
                        .shared_pixels
                        .get(&scope)
                        .is_some_and(|group| group.contains_key(hash))
                    && self
                        .shared_holds
                        .get(&scope)
                        .and_then(|holds| holds.get(hash))
                        .is_none_or(|hold| {
                            hold.retry_cost
                                .is_some_and(|cost| self.shared_room(cost, now))
                        })
            }
            ImageViewScope::Private(home) => !self.authorized(home, hash),
            ImageViewScope::Hidden => false,
        }
    }

    /// Call when an authenticated attachment becomes ready or member state
    /// is refreshed. A scope-wide reset cannot release another pane's memo.
    pub fn invalidate_shared_previews(
        &mut self,
        scope: ImageViewScope,
        hash: Option<&str>,
    ) -> bool {
        let paint = self
            .preview_paint
            .get_mut()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(hash) = hash {
            let Some(group) = self.shared_holds.get_mut(&scope) else {
                return false;
            };
            let removed = group.remove(hash);
            if let Some(hold) = &removed {
                paint.forget(hold.slot);
            }
            if group.is_empty() {
                self.shared_holds.remove(&scope);
            }
            removed.is_some()
        } else if let Some(group) = self.shared_holds.remove(&scope) {
            for hold in group.values() {
                paint.forget(hold.slot);
            }
            true
        } else {
            false
        }
    }

    pub fn preview_deadline(&self) -> Option<Instant> {
        self.demands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .check_room
            .front()
            .map(|(_, due)| *due)
    }

    pub fn take_demands(&mut self, now: Instant) -> VecDeque<(ImageViewScope, String)> {
        let pending = self.demands.get_mut().unwrap_or_else(|p| p.into_inner());
        let mut due = Vec::new();
        while pending
            .check_room
            .front()
            .is_some_and(|(_, due)| *due <= now)
        {
            if let Some((key, _)) = pending.check_room.pop_front() {
                due.push(key);
            }
        }
        pending.keys.clear();
        let mut queue = std::mem::take(&mut pending.queue);
        // Every pane has now painted. An early missing row cannot retire a
        // hold for a later visible row in this same frame.
        queue.retain(|(scope, hash)| self.needs_preview_at(*scope, hash, now));
        for key in due {
            if queue.len() < DEMAND_LIMIT
                && self.needs_preview_at(key.0, &key.1, now)
                && !queue.contains(&key)
            {
                queue.push_back(key);
            }
        }
        queue
    }

    fn shared_room(&self, needed: usize, now: Instant) -> bool {
        if needed > SHARED_BYTES {
            return false;
        }
        if self.shared_count < MASTER_COUNT && self.shared_bytes + needed <= SHARED_BYTES {
            return true;
        }
        let mut count = self.shared_count;
        let mut bytes = self.shared_bytes;
        for image in self.shared_pixels.values().flat_map(|group| group.values()) {
            let used = *image.used.lock().unwrap_or_else(|p| p.into_inner());
            if now.saturating_duration_since(used) >= VISIBLE_GRACE {
                count -= 1;
                bytes -= image.bytes;
                if count < MASTER_COUNT && bytes + needed <= SHARED_BYTES {
                    return true;
                }
            }
        }
        false
    }

    /// Place a checked shared image in its exact workspace/document/genesis
    /// slot. Recent draw access pins visible images. If they already fill
    /// the budget, remember how much room this image needs before retrying.
    pub fn insert_shared(
        &mut self,
        scope: ImageViewScope,
        hash: &str,
        brush: ImageBrush,
        mip: Option<ImageBrush>,
    ) -> bool {
        if !scope.attachment_pixels() {
            return false;
        }
        if self
            .shared_pixels
            .get(&scope)
            .is_some_and(|group| group.contains_key(hash))
        {
            return false;
        }
        let bytes = brush.image.data.data().len()
            + mip.as_ref().map_or(0, |mip| mip.image.data.data().len());
        if !self.shared_room(bytes, Instant::now()) {
            return self.set_shared_hold(scope, hash, "shared_preview_budget", Some(bytes));
        }
        while self.shared_count >= MASTER_COUNT || self.shared_bytes + bytes > SHARED_BYTES {
            let Some((old_scope, old_hash)) = self
                .shared_pixels
                .iter()
                .flat_map(|(scope, group)| {
                    group.iter().map(move |(hash, image)| {
                        (
                            *scope,
                            hash,
                            *image.used.lock().unwrap_or_else(|p| p.into_inner()),
                        )
                    })
                })
                .min_by_key(|(_, _, used)| *used)
                .map(|(scope, hash, _)| (scope, hash.clone()))
            else {
                return false;
            };
            let group = self
                .shared_pixels
                .get_mut(&old_scope)
                .expect("selected group");
            let old = group.remove(&old_hash).expect("selected image");
            self.shared_bytes -= old.bytes;
            self.shared_count -= 1;
            if group.is_empty() {
                self.shared_pixels.remove(&old_scope);
            }
        }
        self.shared_pixels.entry(scope).or_default().insert(
            hash.to_owned(),
            SharedImage {
                brush: Arc::new(brush),
                mip: mip.map(Arc::new),
                used: Mutex::new(Instant::now()),
                bytes,
            },
        );
        self.shared_bytes += bytes;
        self.shared_count += 1;
        self.invalidate_shared_previews(scope, Some(hash));
        true
    }

    pub fn set_shared_hold(
        &mut self,
        scope: ImageViewScope,
        hash: &str,
        reason: &'static str,
        retry_cost: Option<usize>,
    ) -> bool {
        self.set_shared_hold_details(scope, hash, reason, retry_cost, None)
    }

    pub fn set_shared_transfer_hold(
        &mut self,
        scope: ImageViewScope,
        hash: &str,
        reason: &'static str,
        bytes: Option<u64>,
    ) -> bool {
        self.set_shared_hold_details(scope, hash, reason, None, bytes)
    }

    fn set_shared_hold_details(
        &mut self,
        scope: ImageViewScope,
        hash: &str,
        reason: &'static str,
        retry_cost: Option<usize>,
        transfer_bytes: Option<u64>,
    ) -> bool {
        if self
            .shared_holds
            .get(&scope)
            .and_then(|group| group.get(hash))
            .is_some_and(|hold| {
                hold.reason == reason
                    && hold.retry_cost == retry_cost
                    && hold.transfer_bytes == transfer_bytes
            })
        {
            return false;
        }
        if let Some(hold) = self
            .shared_holds
            .get_mut(&scope)
            .and_then(|group| group.get_mut(hash))
        {
            hold.reason = reason;
            hold.retry_cost = retry_cost;
            hold.transfer_bytes = transfer_bytes;
            return true;
        }
        let paint = self
            .preview_paint
            .get_mut()
            .unwrap_or_else(|p| p.into_inner());
        if paint.occupied == u128::MAX {
            let unpinned = !paint.pinned();
            if unpinned == 0 {
                return false;
            }
            let slot = unpinned.trailing_zeros() as u8;
            let candidate = self.shared_holds.iter().find_map(|(scope, group)| {
                group
                    .iter()
                    .find(|(_, hold)| hold.slot == slot)
                    .map(|(hash, _)| (*scope, hash.to_owned()))
            });
            let Some((old_scope, old_hash)) = candidate else {
                return false;
            };
            self.invalidate_shared_previews(old_scope, Some(&old_hash));
        }
        let paint = self
            .preview_paint
            .get_mut()
            .unwrap_or_else(|p| p.into_inner());
        let slot = (!paint.occupied).trailing_zeros() as u8;
        paint.occupied |= 1 << slot;
        let key = (scope, hash.to_owned());
        for window in paint.windows.values_mut() {
            if window.missing.remove(&key) {
                window.pins |= 1 << slot;
            }
        }
        self.shared_holds.entry(scope).or_default().insert(
            key.1,
            SharedHold {
                reason,
                retry_cost,
                transfer_bytes,
                slot,
            },
        );
        true
    }

    pub fn has_shared_holds(&self, scope: ImageViewScope) -> bool {
        self.shared_holds.contains_key(&scope)
    }

    pub fn shared_picture_action(&self, hash: &str) -> Option<PictureTransferAction> {
        if matches!(self.view_scope(), ImageViewScope::OwnCopy { .. }) {
            return (self.hold(hash) == Some("shared_attachment_save"))
                .then_some(PictureTransferAction::Save);
        }
        if !self.view_scope().attachment_pixels() {
            return None;
        }
        match self.hold(hash)? {
            "shared_attachment_show" => Some(PictureTransferAction::Show),
            "shared_attachment_save" => Some(PictureTransferAction::Save),
            "shared_attachment_workspace_budget" | "shared_attachment_free_space" => {
                Some(PictureTransferAction::Retry)
            }
            _ => None,
        }
    }

    pub fn shared_picture_description(&self, lang: koru_i18n::Lang, hash: &str) -> Option<String> {
        use koru_i18n::{Key, fill, number::decimal, t};
        if !self.view_scope().attachment_pixels() {
            return None;
        }
        let label = match self.hold(hash) {
            Some("shared_attachment_arriving") => Key::ImageAttachmentArriving,
            Some("shared_attachment_show") => {
                let bytes = self.shared_transfer_size(hash)?;
                let mib = decimal(lang, bytes.div_ceil(1024 * 1024));
                return Some(fill(t(lang, Key::ImageAttachmentLarge), &[&mib]));
            }
            Some("shared_attachment_save" | "shared_preview_too_large") => {
                Key::ImagePreviewTooLarge
            }
            Some("shared_attachment_workspace_budget") => Key::ImageAttachmentWorkspaceBudget,
            Some("shared_attachment_free_space") => Key::ImageAttachmentFreeSpace,
            Some("shared_preview_budget") => Key::ImagePreviewBudget,
            Some("shared_preview_unavailable") => Key::ImagePreviewUnavailable,
            _ => Key::ImagePreviewNotHere,
        };
        Some(t(lang, label).to_owned())
    }

    fn shared_transfer_size(&self, hash: &str) -> Option<u64> {
        self.shared_holds
            .get(&self.view_scope())?
            .get(hash)?
            .transfer_bytes
    }

    /// Whether a read of this hash has been proved for `scope`.
    ///
    /// Distinct from [`contains`](Self::contains): pixels can be absent for a
    /// hash this workspace is allowed to read — it has simply not been decoded
    /// yet — and that is work to schedule rather than a refusal.
    pub fn authorized(&self, scope: Scope, hash: &str) -> bool {
        self.authorized
            .get(hash)
            .is_some_and(|scopes| scopes.contains(&scope))
    }

    /// Whether a decoded image is on hand for this hash **and the current
    /// scope may see it**.
    ///
    /// The second half is not a detail: one object serves every workspace
    /// associated with it, so decoded pixels prove nothing about whether *this*
    /// workspace holds a record of them. Drawing them anyway would show a
    /// person content that is not in the workspace they are looking at, which
    /// is a correctness bug rather than a cache hit.
    pub fn contains(&self, hash: &str) -> bool {
        let scope = self.view_scope();
        match scope {
            ImageViewScope::Private(scope) => {
                self.pixels.contains_key(hash) && self.authorized(scope, hash)
            }
            ImageViewScope::Shared { .. } | ImageViewScope::OwnCopy { .. } => self
                .shared_pixels
                .get(&scope)
                .is_some_and(|group| group.contains_key(hash)),
            ImageViewScope::Hidden => false,
        }
    }

    /// The decoded image for this hash, if it has been decoded here and the
    /// current scope is associated with it.
    pub fn get(&self, hash: &str) -> Option<&Arc<ImageBrush>> {
        let scope = self.view_scope();
        match scope {
            ImageViewScope::Private(home) => {
                if self.authorized(home, hash) {
                    self.pixels.get(hash)
                } else {
                    if self.demand_private && !self.holds.contains_key(hash) {
                        self.demand(scope, hash);
                    }
                    None
                }
            }
            ImageViewScope::Shared { .. } | ImageViewScope::OwnCopy { .. } => {
                let image = self
                    .shared_pixels
                    .get(&scope)
                    .and_then(|group| group.get(hash));
                if let Some(image) = image {
                    *image.used.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
                    Some(&image.brush)
                } else {
                    self.demand(scope, hash);
                    None
                }
            }
            _ => None,
        }
    }

    /// Clone decoded brushes for a viewer using the current drawing scope.
    /// No decode or resampling runs on the window thread.
    pub fn cached_levels(&self, hash: &str) -> Option<Vec<ImageBrush>> {
        let full = self.get(hash)?;
        let mut levels = vec![(**full).clone()];
        let scope = self.view_scope();
        if scope.attachment_pixels() {
            if let Some(mip) = self
                .shared_pixels
                .get(&scope)
                .and_then(|images| images.get(hash))
                .and_then(|image| image.mip.as_ref())
            {
                levels.push((**mip).clone());
            }
        } else {
            let mips = self.mips.lock().unwrap_or_else(|p| p.into_inner());
            levels.extend(
                mips.iter()
                    .filter(|((key, _), _)| key == hash)
                    .map(|(_, mip)| (**mip).clone()),
            );
        }
        levels.sort_by_key(|image| std::cmp::Reverse(image.image.width.max(image.image.height)));
        Some(levels)
    }

    /// The image for `hash` resampled so its larger axis is no more than
    /// `wanted` device pixels, cached by quantised size.
    ///
    /// **vello has no mipmaps** (see [`crate::brand`]): `Scene::draw_image`
    /// samples the source with a single tap, so a full-resolution picture drawn
    /// into a small display box is point-sampled and — worse — its whole texture
    /// is still sampled every frame. The master is downscaled here on the CPU,
    /// once per size, so both the draw and the vello render touch a small image.
    /// Sizes are quantised to powers of two, so a resize or zoom cannot thrash
    /// the cache; a master yields at most `log2(native)` entries.
    pub fn scaled(&self, hash: &str, wanted: u32) -> Option<Arc<ImageBrush>> {
        let full = self.get(hash)?.clone();
        // Shared pixels are already bounded and scaled by the helper. Do not
        // do a new allocation-heavy resample on the window thread.
        let scope = self.view_scope();
        if scope.attachment_pixels() {
            let mip = self
                .shared_pixels
                .get(&scope)
                .and_then(|group| group.get(hash))
                .and_then(|image| image.mip.as_ref())
                .filter(|mip| wanted <= mip.image.width.max(mip.image.height));
            return Some(mip.cloned().unwrap_or(full));
        }
        let Some(size) = mip_size(&full, wanted) else {
            return Some(full);
        };
        let key = (hash.to_string(), size);
        {
            let mips = self.mips.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(mip) = mips.get(&key) {
                return Some(mip.clone());
            }
        }
        let brush = Arc::new(downscale(&full, size)?);
        let mut mips = self.mips.lock().unwrap_or_else(|p| p.into_inner());
        Some(mips.entry(key).or_insert_with(|| brush.clone()).clone())
    }

    /// **File a mip somebody else already paid for**, so the first
    /// [`scaled`](Self::scaled) at that size is a lookup.
    ///
    /// The lazy path above runs on whichever thread draws — the event loop —
    /// and a Lanczos pass over a full-screen screenshot is hundreds of
    /// milliseconds there. An image the shell has just decoded on a worker
    /// can have its display-sized mip built on the same worker; `size` must be
    /// the [`mip_size`] of the master for the size the view will ask for, or
    /// the entry is simply never hit. Ignored unless the master is here.
    pub fn insert_mip(&self, hash: &str, size: u32, mip: ImageBrush) {
        if !self.pixels.contains_key(hash) {
            return;
        }
        let mut mips = self.mips.lock().unwrap_or_else(|p| p.into_inner());
        mips.entry((hash.to_string(), size))
            .or_insert_with(|| Arc::new(mip));
    }

    /// Record the devices a parked hydration is waiting on for this hash.
    pub fn set_pending(&mut self, hash: &str, waiting_on: Vec<String>) {
        self.pending.insert(hash.to_string(), waiting_on);
    }

    /// Forget a pending wait — the hydration failed for good, so the
    /// placeholder must stop claiming it is waiting. Returns whether there was
    /// anything to forget.
    pub fn clear_pending(&mut self, hash: &str) -> bool {
        self.pending.remove(hash).is_some()
    }

    /// The devices a missing image is known to be waiting on, if any.
    pub fn pending(&self, hash: &str) -> Option<&[String]> {
        if matches!(self.view_scope(), ImageViewScope::Private(_)) {
            self.pending.get(hash).map(Vec::as_slice)
        } else {
            None
        }
    }

    /// **Record why blob transfer is holding this hash** — the Store's own
    /// stable code, or `None` when the last attempt named no hold.
    ///
    /// Returns whether the answer moved, so a caller can skip a redraw it
    /// does not need: this arrives on every retry and the retry cadence
    /// re-reports the same hold every few seconds.
    pub fn set_hold(&mut self, hash: &str, hold: Option<&str>) -> bool {
        match hold {
            Some(hold) => {
                if self.holds.get(hash).map(String::as_str) == Some(hold) {
                    return false;
                }
                self.holds.insert(hash.to_string(), hold.to_string());
                true
            }
            None => self.holds.remove(hash).is_some(),
        }
    }

    /// Why blob transfer is holding this hash, if the Store has said.
    pub fn hold(&self, hash: &str) -> Option<&str> {
        let scope = self.view_scope();
        match scope {
            ImageViewScope::Shared { .. } | ImageViewScope::OwnCopy { .. } => self
                .shared_holds
                .get(&scope)
                .and_then(|group| group.get(hash))
                .map(|hold| hold.reason)
                .or_else(|| (!self.memo_has_room()).then_some("shared_preview_unavailable")),
            ImageViewScope::Private(_) => self.holds.get(hash).map(String::as_str),
            ImageViewScope::Hidden => None,
        }
    }
}

/// The quantised larger axis [`ImageCache::scaled`] files a mip of `full`
/// under for a draw that wants `wanted` device pixels, or `None` when the
/// master itself is drawn (it is already that small, or nothing was asked).
///
/// Powers of two, so a resize or zoom cannot thrash the cache. Public so a
/// worker can build the same entry ahead of the draw ([`downscale`],
/// [`ImageCache::insert_mip`]) without a second copy of the rule.
pub fn mip_size(full: &ImageBrush, wanted: u32) -> Option<u32> {
    let native = full.image.width.max(full.image.height);
    if wanted == 0 || native <= wanted {
        return None;
    }
    let size = wanted.next_power_of_two().min(native);
    (size < native).then_some(size)
}

/// `full` resampled so its larger axis is `size` pixels, aspect kept.
///
/// **Expensive** — a Lanczos pass over every source pixel — which is why it is
/// its own function: [`ImageCache::scaled`] calls it lazily at draw time, and a
/// worker that has just decoded an image calls it before the draw ever asks.
pub fn downscale(full: &ImageBrush, size: u32) -> Option<ImageBrush> {
    let (iw, ih) = (full.image.width, full.image.height);
    let (tw, th) = if iw >= ih {
        (size, ((ih as u64 * size as u64) / iw as u64).max(1) as u32)
    } else {
        (((iw as u64 * size as u64) / ih as u64).max(1) as u32, size)
    };
    let rgba = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(iw, ih, full.image.data.data())?;
    let small = image::imageops::resize(&rgba, tw, th, image::imageops::FilterType::Lanczos3);
    Some(ImageBrush::new(ImageData {
        data: Blob::new(Arc::new(small.into_raw())),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width: tw,
        height: th,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_scope(document: u128, epoch: u8) -> ImageViewScope {
        ImageViewScope::Shared {
            workspace: 4,
            document,
            genesis: [epoch; 64],
        }
    }

    #[test]
    fn own_copy_pixels_require_their_own_authority_and_exact_epoch() {
        let mut cache = ImageCache::for_workspace();
        let member = shared_scope(10, 1);
        let own = ImageViewScope::OwnCopy {
            workspace: 4,
            document: 10,
            genesis: [1; 64],
            access_epoch: 7,
        };
        let stale = ImageViewScope::OwnCopy {
            workspace: 4,
            document: 10,
            genesis: [1; 64],
            access_epoch: 6,
        };
        assert!(cache.insert_shared(member, "photo", brush(4, 4), None));
        assert!(cache.insert_shared(stale, "photo", brush(3, 3), None));
        assert!(cache.set_shared_transfer_hold(own, "oversize", "shared_attachment_save", None));
        assert!(cache.set_shared_transfer_hold(
            own,
            "member-only",
            "shared_attachment_show",
            Some(32 * 1024 * 1024)
        ));
        {
            let _scope = cache.in_view_scope(own);
            assert!(!cache.contains("photo"));
            assert_eq!(
                cache.shared_picture_action("oversize"),
                Some(PictureTransferAction::Save)
            );
            assert_eq!(cache.shared_picture_action("member-only"), None);
        }
        assert!(cache.insert_shared(own, "photo", brush(2, 2), None));
        let _scope = cache.in_view_scope(own);
        assert_eq!(cache.get("photo").unwrap().image.width, 2);
    }

    #[test]
    fn shared_images_require_the_exact_pane_and_activation() {
        let mut cache = ImageCache::for_workspace();
        cache.insert(4, "same", brush(4, 4));
        let a = shared_scope(10, 1);
        let b = shared_scope(11, 1);
        assert!(cache.insert_shared(a, "same", brush(2, 2), None));
        assert!(cache.insert_shared(b, "same", brush(3, 3), None));
        for (scope, expected) in [
            (a, Some(2)),
            (b, Some(3)),
            (shared_scope(10, 2), None),
            (ImageViewScope::Private(4), Some(4)),
        ] {
            let _scope = cache.in_view_scope(scope);
            assert_eq!(cache.get("same").map(|b| b.image.width), expected);
            assert_eq!(
                cache
                    .cached_levels("same")
                    .map(|levels| levels[0].image.width),
                expected
            );
        }
    }

    #[test]
    fn demand_is_coalesced_and_limited_and_an_arrival_releases_only_its_own_hold() {
        let mut cache = ImageCache::for_workspace();
        let a = shared_scope(10, 1);
        let b = shared_scope(11, 1);
        for scope in [a, b] {
            cache.set_shared_hold(scope, "missing", "shared_preview_missing", None);
        }
        assert!(cache.invalidate_shared_previews(a, Some("missing")));
        assert!(cache.needs_preview(a, "missing"));
        assert!(!cache.needs_preview(b, "missing"));
        {
            let _scope = cache.in_view_scope(a);
            for number in 0..(DEMAND_LIMIT * 2) {
                let hash = number.to_string();
                assert!(cache.get(&hash).is_none());
                assert!(cache.get(&hash).is_none());
            }
        }
        let queued = cache.take_demands(Instant::now());
        assert_eq!(queued.len(), DEMAND_LIMIT);
        assert_eq!(queued.iter().collect::<HashSet<_>>().len(), DEMAND_LIMIT);
    }

    #[test]
    fn near_budget_preserves_recent_images_then_replaces_an_offscreen_image() {
        let mut cache = ImageCache::for_workspace();
        let a = shared_scope(10, 1);
        assert!(cache.insert_shared(a, "first", brush(2, 2), None));
        cache.shared_bytes = SHARED_BYTES;
        assert!(cache.insert_shared(a, "second", brush(2, 2), None));
        assert!(
            !cache.needs_preview(a, "second"),
            "a visible image is pinned"
        );
        {
            let _scope = cache.in_view_scope(a);
            assert!(cache.get("second").is_none());
        }
        let due = cache.preview_deadline().unwrap();
        assert!(
            cache
                .take_demands(due - Duration::from_millis(1))
                .is_empty()
        );
        assert_eq!(
            cache.take_demands(due).into_iter().collect::<Vec<_>>(),
            [(a, "second".to_owned())]
        );
        let image = cache
            .shared_pixels
            .get_mut(&a)
            .unwrap()
            .get_mut("first")
            .unwrap();
        *image.used.get_mut().unwrap() = Instant::now() - VISIBLE_GRACE;
        assert!(cache.needs_preview(a, "second"));
        assert!(cache.insert_shared(a, "second", brush(2, 2), None));
        let _scope = cache.in_view_scope(a);
        assert!(cache.get("first").is_none());
        assert!(cache.get("second").is_some());
    }

    #[test]
    fn full_visible_holds_are_pinned_even_if_an_overflow_picture_paints_first() {
        let mut cache = ImageCache::for_workspace();
        let a = shared_scope(10, 1);
        for index in 0..SHARED_HOLD_LIMIT {
            assert!(cache.set_shared_hold(a, &index.to_string(), "shared_preview_missing", None));
        }
        for _ in 0..3 {
            cache.begin_preview_frame(2);
            {
                let _scope = cache.in_view_scope(a);
                assert!(cache.get("overflow").is_none());
                for index in 0..SHARED_HOLD_LIMIT {
                    assert!(cache.get(&index.to_string()).is_none());
                }
            }
            assert!(cache.take_demands(Instant::now()).is_empty());
            assert!(!cache.set_shared_hold(a, "overflow", "shared_preview_missing", None));
        }
        assert!(cache.preview_deadline().is_none());

        cache.begin_preview_frame(1);
        {
            let _scope = cache.in_view_scope(a);
            assert!(cache.get("overflow").is_none());
        }
        assert!(
            cache.take_demands(Instant::now()).is_empty(),
            "other window still has these holds onscreen"
        );
        cache.forget_preview_window(2);
        assert!(cache.needs_preview(a, "overflow"));
    }

    #[test]
    fn scrolling_across_more_than_a_full_batch_allows_a_retired_pair_to_return() {
        let mut cache = ImageCache::for_workspace();
        let a = shared_scope(10, 1);
        let b = shared_scope(11, 1);
        for index in 0..80 {
            assert!(cache.set_shared_hold(a, &index.to_string(), "shared_preview_missing", None));
        }
        cache.begin_preview_frame(1);
        {
            let _scope = cache.in_view_scope(b);
            for index in 0..80 {
                assert!(cache.get(&index.to_string()).is_none());
            }
        }
        assert_eq!(cache.take_demands(Instant::now()).len(), 80);
        // A different window paints after this demand, before it completes.
        cache.begin_preview_frame(2);
        for index in 0..80 {
            assert!(cache.set_shared_hold(b, &index.to_string(), "shared_preview_missing", None));
        }
        assert_eq!(
            cache.shared_holds.values().map(HashMap::len).sum::<usize>(),
            SHARED_HOLD_LIMIT
        );
        let retired = (0..80)
            .map(|i| i.to_string())
            .find(|hash| !cache.has_shared_hold(a, hash))
            .unwrap();
        assert!(cache.has_shared_hold(b, &retired));
        assert_eq!(
            cache.preview_paint.get_mut().unwrap().pinned().count_ones(),
            80
        );
        assert!(
            !cache
                .preview_paint
                .get_mut()
                .unwrap()
                .windows
                .contains_key(&2)
        );
        cache.begin_preview_frame(1);
        assert_eq!(cache.preview_paint.get_mut().unwrap().pinned(), 0);
        {
            let _scope = cache.in_view_scope(a);
            assert!(cache.get(&retired).is_none());
        }
        assert_eq!(
            cache
                .take_demands(Instant::now())
                .into_iter()
                .collect::<Vec<_>>(),
            [(a, retired.clone())]
        );
        assert!(cache.set_shared_hold(a, &retired, "shared_preview_missing", None));
        assert!(cache.has_shared_hold(a, &retired));
        assert!(!cache.needs_preview(a, &retired));
    }

    /// A mip built off the draw thread is the one the draw uses: the first
    /// `scaled` at that size hands back the filed entry rather than resampling
    /// the master again on the event loop.
    #[test]
    fn a_mip_filed_ahead_is_the_one_a_draw_gets() {
        let mut cache = ImageCache::new();
        let master = brush(64, 32);
        let size = mip_size(&master, 20).expect("a 64px master is mipped for 20px");
        assert_eq!(size, 32);
        let mip = downscale(&master, size).expect("downscaled");
        assert_eq!((mip.image.width, mip.image.height), (32, 16));
        let filed = mip.image.data.data().as_ptr();
        cache.insert(ONE, "h", master);
        cache.set_scope(ONE);
        cache.insert_mip("h", size, mip);
        let drawn = cache.scaled("h", 20).expect("drawn");
        assert_eq!(drawn.image.data.data().as_ptr(), filed);
        // A master already small enough is drawn as itself.
        assert_eq!(mip_size(&brush(16, 8), 20), None);
    }

    #[test]
    fn a_mip_for_pixels_that_are_not_here_is_not_filed() {
        let cache = ImageCache::new();
        let mip = brush(4, 4);
        cache.insert_mip("h", 4, mip);
        assert!(cache.mips.lock().unwrap().is_empty());
    }

    fn brush(w: u32, h: u32) -> ImageBrush {
        let rgba = image::RgbaImage::from_pixel(w, h, image::Rgba([128, 64, 32, 255]));
        ImageBrush::new(ImageData {
            data: Blob::new(Arc::new(rgba.into_raw())),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: w,
            height: h,
        })
    }

    // ------------------------------------------- association, not just pixels

    const ONE: Scope = 0x0000_0001_0000_4000_8000_0000_0000_0001;
    const TWO: Scope = 0x0000_0002_0000_4000_8000_0000_0000_0002;

    #[test]
    fn a_workspace_that_was_never_proved_sees_nothing() {
        // The file may well be on this disk — one object serves every
        // associated workspace — and the pixels may well be decoded in this
        // very process. Neither is permission, and this cache is the last
        // place that could get that wrong before a person sees it.
        let mut cache = ImageCache::new();
        cache.insert(ONE, "h", brush(8, 8));
        assert!(cache.authorized(ONE, "h"));
        assert!(!cache.authorized(TWO, "h"));

        cache.set_scope(TWO);
        assert!(
            !cache.contains("h"),
            "an unassociated workspace draws a placeholder"
        );
        assert!(cache.get("h").is_none());
        assert!(cache.scaled("h", 4).is_none());
    }

    #[test]
    fn switching_away_and_back_does_not_discard_identical_pixels() {
        // What the scope is for: a tab change used to empty the whole cache,
        // so every picture was read and decoded again on the way back — on the
        // thread that has to stay responsive.
        let mut cache = ImageCache::new();
        cache.insert(ONE, "h", brush(8, 8));
        cache.set_scope(ONE);
        let first = cache.get("h").expect("decoded").clone();

        cache.set_scope(TWO);
        assert!(!cache.contains("h"));
        cache.set_scope(ONE);
        assert!(
            Arc::ptr_eq(&first, cache.get("h").expect("the same pixels")),
            "the permission moved; the pixels never went anywhere"
        );
    }

    #[test]
    fn a_picture_in_two_workspaces_is_one_decode_and_two_permissions() {
        let mut cache = ImageCache::new();
        cache.insert(ONE, "h", brush(8, 8));
        cache.set_scope(ONE);
        let pixels = cache.get("h").expect("decoded").clone();
        // The second workspace proves its own read; the pixels are not
        // duplicated, because content addressing already made them one thing.
        cache.insert(TWO, "h", brush(8, 8));
        cache.set_scope(TWO);
        assert!(Arc::ptr_eq(
            &pixels,
            cache.get("h").expect("still one copy")
        ));
        cache.set_scope(ONE);
        assert!(cache.contains("h"), "and the first workspace kept it");
    }

    #[test]
    fn a_mip_is_the_same_permission_as_its_master() {
        let mut cache = ImageCache::new();
        cache.insert(ONE, "h", brush(400, 200));
        cache.set_scope(ONE);
        let mip = cache.scaled("h", 64).expect("a mip");
        assert_eq!((mip.image.width, mip.image.height), (64, 32));

        cache.set_scope(TWO);
        assert!(
            cache.scaled("h", 64).is_none(),
            "a smaller copy of a picture is still that picture"
        );
    }

    #[test]
    fn scaled_returns_the_master_when_the_wanted_size_exceeds_native() {
        let mut cache = ImageCache::new();
        cache.insert(ImageCache::UNSCOPED, "h", brush(64, 32));
        let out = cache.scaled("h", 128).unwrap();
        assert_eq!((out.image.width, out.image.height), (64, 32));
    }

    #[test]
    fn scaled_downsamples_preserving_aspect_ratio_and_caches() {
        let mut cache = ImageCache::new();
        cache.insert(ImageCache::UNSCOPED, "h", brush(400, 200));
        let small = cache.scaled("h", 64).unwrap();
        assert_eq!((small.image.width, small.image.height), (64, 32));
        let again = cache.scaled("h", 64).unwrap();
        assert!(
            Arc::ptr_eq(&small, &again),
            "same size reuses the cached mip"
        );
    }

    // ------------------------------------------------- what a size tier costs

    fn resident(brush: &ImageBrush) -> u64 {
        brush.image.width as u64 * brush.image.height as u64 * 4
    }

    /// Best of `reps` — the cheapest run is the one least disturbed by whatever
    /// else cargo is running in parallel.
    fn best_resample_ms(iw: u32, ih: u32, wanted: u32, reps: usize) -> f64 {
        let mut best = f64::MAX;
        for _ in 0..reps {
            // A fresh cache every time: `scaled` is only expensive on a miss.
            let mut cache = ImageCache::new();
            cache.insert(ImageCache::UNSCOPED, "h", brush(iw, ih));
            let at = std::time::Instant::now();
            let out = cache.scaled("h", wanted).expect("a mip");
            best = best.min(at.elapsed().as_secs_f64() * 1e3);
            assert!(out.image.width < iw, "the tier really was resampled");
        }
        best
    }

    /// **A 2× display asks for twice the size, which lands a tier higher.** What
    /// that costs is two different answers, and only one of them is the obvious
    /// one.
    ///
    /// *Resident bytes: exactly four times*, and this is arithmetic, so it is
    /// asserted exactly.
    ///
    /// *Resample time: about the same.* `image::imageops::resize` is separable
    /// and, downscaling, its filter support grows as the tier shrinks — so the
    /// horizontal pass costs about `source pixels` whatever the output is, and
    /// the tier only moves the smaller vertical pass. Measured on this tree
    /// (Apple M-series, `[profile.dev.package."*"] opt-level = 3`): a 3000×2000
    /// master resampled to the 1024 tier took 672 ms and to the 2048 tier
    /// 902 ms — 1.34×, against 4× the output pixels. Three runs gave 1.05,
    /// 1.16 and 1.34.
    ///
    /// **The ratio is the assertion, never a millisecond budget** — a budget
    /// passes on a fast machine and gets relaxed until it says nothing, which
    /// is what happened to `opening_a_tab_does_not_re_read_the_fonts` through a
    /// 125× regression (`guide/contributing/PRINCIPLES.md`, "measure ratios"). The bound
    /// below is loose enough for a busy machine and still fails if the resample
    /// ever becomes output-bound, which is the change that would make a retina
    /// display cost four times a 1× one.
    #[test]
    fn a_size_tier_costs_four_times_the_bytes_and_about_the_same_time() {
        let mut cache = ImageCache::new();
        cache.insert(ImageCache::UNSCOPED, "h", brush(1200, 800));
        let low = cache.scaled("h", 200).expect("the 256 tier");
        let high = cache.scaled("h", 400).expect("the 512 tier");
        assert_eq!((low.image.width, low.image.height), (256, 170));
        assert_eq!((high.image.width, high.image.height), (512, 341));
        let bytes = resident(&high) as f64 / resident(&low) as f64;
        assert!(
            (3.9..4.1).contains(&bytes),
            "a tier up is four times the resident pixels: {bytes:.2}x"
        );

        let low_ms = best_resample_ms(1200, 800, 200, 3);
        let high_ms = best_resample_ms(1200, 800, 400, 3);
        assert!(
            high_ms < low_ms * 2.5,
            "the resample follows the source, not the tier: \
             {low_ms:.1} ms -> {high_ms:.1} ms is {:.2}x for 4x the output",
            high_ms / low_ms
        );
    }

    /// **Nothing evicts a mip, and the measurement says that is survivable.**
    ///
    /// Tiers are powers of two below the master's larger axis, so every tier a
    /// session can produce for one image sums to at most 4/3 of its *largest*
    /// tier — and the largest tier is smaller than the master, which lives in
    /// `map` and is not evicted either. So mips can never be the larger half of
    /// what this cache holds, and evicting them without evicting masters could
    /// not reclaim most of it.
    ///
    /// Worked: a 3000×2000 master (22.9 MB resident) dragged between a 1× and a
    /// 2× display and resized across a tier produces the 512, 1024 and 2048
    /// tiers — 14.0 MB, **0.61× the master**. An LRU here is therefore a
    /// decision about `map`, not about `mips`; it is not taken in this test's
    /// name. Recorded so it is not re-argued from first principles.
    #[test]
    fn every_mip_of_one_image_together_stays_under_its_master() {
        let cache = {
            let mut cache = ImageCache::new();
            cache.insert(ImageCache::UNSCOPED, "h", brush(1200, 800));
            cache
        };
        // Every tier this master can yield, which is more than a session would.
        let mut wanted = 1u32;
        while wanted < 1200 {
            let _ = cache.scaled("h", wanted);
            wanted *= 2;
        }
        let master = resident(cache.get("h").expect("the master"));
        let mips: u64 = cache
            .mips
            .lock()
            .expect("no poisoned mips")
            .values()
            .map(|b| resident(b))
            .sum();
        assert!(
            mips < master,
            "every tier at once is still under the master it came from: \
             {mips} vs {master}"
        );
        assert!(
            mips as f64 > master as f64 * 0.2,
            "the bound is worth stating: the mips are a real fraction, \
             {mips} vs {master}"
        );
    }

    /// The one that is not obvious: **on a 2× display a mid-sized picture skips
    /// the mip entirely.** `wanted` doubles, `next_power_of_two` lands at or
    /// above the native size, and `scaled` hands back the master — so vello
    /// point-samples the full-resolution texture instead. Less CPU than the 1×
    /// path, not more; whether it *looks* right on a retina screen is the half
    /// of M3 that needs a person.
    #[test]
    fn a_retina_ask_above_the_native_size_returns_the_master_unresampled() {
        let mut cache = ImageCache::new();
        cache.insert(ImageCache::UNSCOPED, "h", brush(1500, 1000));
        let one_x = cache.scaled("h", 800).expect("the 1024 tier");
        assert_eq!(one_x.image.width, 1024, "1x builds a mip");
        let two_x = cache.scaled("h", 1600).expect("the master");
        assert!(
            Arc::ptr_eq(&two_x, cache.get("h").expect("the master")),
            "2x wants 2048, which is above native 1500, so no mip is built"
        );
    }
    #[test]
    fn shared_picture_status_cannot_turn_another_parent_into_a_show_action() {
        let mut cache = ImageCache::new();
        let a = ImageViewScope::Shared {
            workspace: 1,
            document: 2,
            genesis: [b'a'; 64],
        };
        let b = ImageViewScope::Shared {
            workspace: 1,
            document: 3,
            genesis: [b'a'; 64],
        };
        assert!(cache.set_shared_transfer_hold(
            a,
            "picture",
            "shared_attachment_show",
            Some(32 * 1024 * 1024)
        ));
        cache.set_view_scope(a);
        assert_eq!(
            cache.shared_picture_action("picture"),
            Some(PictureTransferAction::Show)
        );
        assert!(
            cache
                .shared_picture_description(koru_i18n::Lang::En, "picture")
                .unwrap()
                .contains("32 MiB")
        );
        cache.set_view_scope(b);
        assert_eq!(cache.shared_picture_action("picture"), None);
        cache.set_view_scope(a);
        assert!(cache.invalidate_shared_previews(a, Some("picture")));
        assert_eq!(cache.shared_picture_action("picture"), None);
    }
}
