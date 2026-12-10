// SPDX-License-Identifier: MPL-2.0

//! Bounded image loading and decoding away from the window thread.
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use koru_core::node::BlobHash;
use koru_core::{DocumentId, WorkspaceId};
use koru_draw::ImageCache;
use koru_draw::image::ImageViewScope;
use koru_read::image_decode::INPUT_LIMIT;
use koru_store_core::errors::{Code, Error};
use koru_store_wire::{AttachmentDemand, AttachmentStatus};
use koru_workspace::{Blobs, Workspace};
use peniko::ImageBrush;
use winit::event_loop::EventLoopProxy;

use crate::app::Wake;
use crate::image_decode::{self, view_scope};

mod attachments;
pub(crate) use attachments::{attachment_scope, own_copy_attachment_scope};

const IMAGE_RETRY_EVERY: Duration = Duration::from_secs(3);
const MAX_DEMAND: usize = 128;
const SHARED_DISPLAY_MIP: u32 = 1_024;

type Key = (ImageViewScope, String);

struct ImageLoadRequest {
    key: Key,
    epoch: u64,
    access_epoch: Option<u64>,
    after_arrival: bool,
    own_copy_basis: Option<koru_store_core::local_read_publication::OwnCopyBasisV1>,
    blobs: Blobs,
}

struct Decoded {
    brush: ImageBrush,
    mip: Option<ImageBrush>,
}

struct ImageLoadResult {
    key: Key,
    epoch: u64,
    access_epoch: Option<u64>,
    after_arrival: bool,
    decoded: Result<Option<Decoded>, Error>,
}

fn document_id(value: u128) -> DocumentId {
    DocumentId::from_uuid(uuid::Uuid::from_u128(value))
}

fn workspace_id(value: u128) -> WorkspaceId {
    WorkspaceId::from_uuid(uuid::Uuid::from_u128(value))
}

fn read_and_decode(request: &ImageLoadRequest) -> Result<Option<Decoded>, Error> {
    let (scope, hash) = &request.key;
    let hash = BlobHash(hash.clone());
    let _watch = koru_core::timing::Watch::start("image.decode-on-worker");
    match (scope, &request.blobs) {
        (ImageViewScope::Shared { document, .. }, Blobs::Store(blobs)) => {
            if !koru_agent_worker::contained_pipe::AVAILABLE {
                return Ok(None);
            }
            let bytes = blobs.get_shared(document_id(*document), &hash, INPUT_LIMIT)?;
            contained_decode(&bytes)
        }
        (ImageViewScope::OwnCopy { .. }, Blobs::Store(blobs)) => {
            if !koru_agent_worker::contained_pipe::AVAILABLE {
                return Ok(None);
            }
            let scope = own_copy_attachment_scope(&request.key)
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let basis = request
                .own_copy_basis
                .as_ref()
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let bytes = blobs.get_own_copy(&scope, basis, INPUT_LIMIT)?;
            contained_decode(&bytes)
        }
        (ImageViewScope::Private(_), Blobs::Store(blobs)) => {
            decode_private_preview(&blobs.get_limited(&hash, INPUT_LIMIT)?)
        }
        (ImageViewScope::Private(_), Blobs::Folder(blobs)) => {
            let bytes = blobs
                .get_limited(&hash, INPUT_LIMIT)
                .map_err(|error| Error::new(Code::BlobNotFound, error.to_string()))?;
            decode_private_preview(&bytes)
        }
        _ => Err(Error::bare(Code::Forbidden)),
    }
}

fn contained_decode(bytes: &[u8]) -> Result<Option<Decoded>, Error> {
    let pixels = match image_decode::shared_pixels(bytes) {
        Ok(Some(pixels)) => pixels,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Err(Error::bare(Code::StorageFailed));
        }
        _ => return Ok(None),
    };
    let brush = image_decode::brush(pixels);
    let mip = koru_draw::image::mip_size(&brush, SHARED_DISPLAY_MIP)
        .and_then(|size| koru_draw::image::downscale(&brush, size));
    Ok(Some(Decoded { brush, mip }))
}

fn decode_private_preview(bytes: &[u8]) -> Result<Option<Decoded>, Error> {
    // A private import can carry bytes previously received in a share.
    // Windows uses containment for the entire persistent picture path.
    if koru_agent_worker::contained_pipe::AVAILABLE {
        contained_decode(bytes)
    } else {
        Ok(private_decode(bytes))
    }
}

fn private_decode(bytes: &[u8]) -> Option<Decoded> {
    use image::{ImageDecoder as _, ImageReader};
    use koru_read::image_decode::{Pixels, RGBA_LIMIT, SOURCE_EDGE, TEXTURE_EDGE, rgba_len};
    if bytes.len() > INPUT_LIMIT {
        return None;
    }
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(SOURCE_EDGE);
    limits.max_image_height = Some(SOURCE_EDGE);
    limits.max_alloc = Some(RGBA_LIMIT);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    let natural = decoder.dimensions();
    rgba_len(natural.0, natural.1)?;
    let decoded = image::DynamicImage::from_decoder(decoder).ok()?;
    let rgba = if natural.0.max(natural.1) > TEXTURE_EDGE {
        decoded.thumbnail(TEXTURE_EDGE, TEXTURE_EDGE).into_rgba8()
    } else {
        decoded.into_rgba8()
    };
    let (width, height) = rgba.dimensions();
    Some(Decoded {
        brush: image_decode::brush(Pixels {
            width,
            height,
            natural,
            rgba: rgba.into_raw(),
        }),
        mip: None,
    })
}

pub struct ImageLoader {
    tx: Option<mpsc::SyncSender<ImageLoadRequest>>,
    rx: mpsc::Receiver<ImageLoadResult>,
    busy: Option<Key>,
    queue: VecDeque<Key>,
    queued: HashSet<Key>,
    epoch: u64,
    retry: HashSet<(WorkspaceId, String)>,
    shared_retry: HashMap<Key, Instant>,
    shared_epochs: HashMap<ImageViewScope, u64>,
    landed: HashSet<Key>,
    transfers: attachments::Transfers,
    retry_due: Option<Instant>,
}

impl ImageLoader {
    pub fn spawn(proxy: &EventLoopProxy<Wake>) -> Self {
        let (requests, request) = mpsc::sync_channel::<ImageLoadRequest>(1);
        let (result, results) = mpsc::sync_channel(1);
        let wake_decode = proxy.clone();
        let worker = std::thread::Builder::new()
            .name("koru-image-loader".into())
            .spawn(move || {
                while let Ok(request) = request.recv() {
                    let decoded = read_and_decode(&request);
                    if result
                        .send(ImageLoadResult {
                            key: request.key,
                            epoch: request.epoch,
                            access_epoch: request.access_epoch,
                            after_arrival: request.after_arrival,
                            decoded,
                        })
                        .is_err()
                    {
                        break;
                    }
                    let _ = wake_decode.send_event(Wake::Store);
                }
            });
        Self::new(
            worker.ok().map(|_| requests),
            results,
            attachments::Transfers::spawn(proxy),
        )
    }

    fn new(
        tx: Option<mpsc::SyncSender<ImageLoadRequest>>,
        rx: mpsc::Receiver<ImageLoadResult>,
        transfers: attachments::Transfers,
    ) -> Self {
        Self {
            tx,
            rx,
            busy: None,
            queue: VecDeque::new(),
            queued: HashSet::new(),
            epoch: 0,
            retry: HashSet::new(),
            shared_retry: HashMap::new(),
            shared_epochs: HashMap::new(),
            landed: HashSet::new(),
            transfers,
            retry_due: None,
        }
    }

    pub fn retry_due(&self) -> Option<Instant> {
        self.retry_due
            .into_iter()
            .chain(self.shared_retry.values().copied())
            .chain(self.transfers.retry_due())
            .min()
    }

    pub fn clear(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.queue.clear();
        self.queued.clear();
        self.retry.clear();
        self.shared_retry.clear();
        self.shared_epochs.clear();
        self.landed.clear();
        self.transfers.clear();
        self.retry_due = None;
    }

    fn enqueue(&mut self, key: Key) {
        if self.queue.len() < MAX_DEMAND
            && self.busy.as_ref() != Some(&key)
            && self.queued.insert(key.clone())
        {
            self.queue.push_back(key);
        }
    }

    fn prioritize(&mut self, key: Key) {
        if self.busy.as_ref() == Some(&key) {
            return;
        }
        if let Some(index) = self.queue.iter().position(|queued| queued == &key) {
            self.queue.remove(index);
        } else {
            if self.queue.len() >= MAX_DEMAND
                && let Some(old) = self.queue.pop_back()
            {
                self.queued.remove(&old);
                self.landed.remove(&old);
            }
            self.queued.insert(key.clone());
        }
        self.queue.push_front(key);
    }

    pub fn decode_missing(
        &mut self,
        workspace: &Workspace,
        current: WorkspaceId,
        images: &mut ImageCache,
        dirty_hashes: Option<Vec<String>>,
    ) -> bool {
        let mut changed = self.refresh_transfer_epochs(workspace, images);
        changed |= self.receive_transfers(workspace, images);
        if let Ok(result) = self.rx.try_recv() {
            self.busy = None;
            if result.epoch == self.epoch {
                changed |= match result.key.0 {
                    ImageViewScope::Shared { .. }
                        if result.access_epoch.is_some()
                            && scope_epoch(workspace, result.key.0) == result.access_epoch =>
                    {
                        if self.landed.contains(&result.key) && !result.after_arrival {
                            // The old local read may finish after the receive
                            // made the object available. Decode the new bytes.
                            self.prioritize(result.key);
                            true
                        } else {
                            self.receive_shared(result, workspace, images)
                        }
                    }
                    ImageViewScope::OwnCopy { .. }
                        if result.access_epoch.is_some()
                            && scope_epoch(workspace, result.key.0) == result.access_epoch =>
                    {
                        self.receive_own_copy(result, images)
                    }
                    ImageViewScope::Private(scope) => self.receive_private(
                        workspace_id(scope),
                        result.key.1,
                        false,
                        result.decoded,
                        current,
                        images,
                    ),
                    _ => false,
                };
            }
        }
        // Drawn images get priority over the private document's prefetch.
        for key in images.take_demands(Instant::now()).into_iter().rev() {
            self.prioritize(key);
        }
        let now = Instant::now();
        let due: Vec<_> = self
            .shared_retry
            .iter()
            .filter(|(_, when)| **when <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due {
            self.shared_retry.remove(&key);
            images.invalidate_shared_previews(key.0, Some(&key.1));
            self.enqueue(key);
        }
        if self.retry_due.is_some_and(|due| Instant::now() >= due) {
            self.retry_due = None;
            let ready = std::mem::take(&mut self.retry);
            for (home, hash) in ready {
                if home == current {
                    self.enqueue((ImageViewScope::Private(home.as_uuid().as_u128()), hash));
                }
            }
        }
        if let Some(hashes) = dirty_hashes {
            for hash in hashes.into_iter().take(MAX_DEMAND) {
                self.enqueue((ImageViewScope::Private(current.as_uuid().as_u128()), hash));
            }
        }
        if self.busy.is_some() {
            return changed;
        }
        while let Some(key @ (scope, _)) = self.queue.pop_front() {
            self.queued.remove(&key);
            if !images.needs_preview(scope, &key.1) {
                continue;
            }
            let blobs = match scope {
                ImageViewScope::Shared { document, .. }
                | ImageViewScope::OwnCopy { document, .. }
                    if view_scope(workspace, document_id(document)) == scope =>
                {
                    workspace
                        .image_blobs_for_document(document_id(document))
                        .map(Blobs::Store)
                }
                ImageViewScope::Private(home) => workspace.image_blobs_in(workspace_id(home)),
                _ => None,
            };
            let access_epoch = scope_epoch(workspace, scope);
            let own_copy_basis = match scope {
                ImageViewScope::OwnCopy { document, .. } => workspace
                    .own_copy_image_authority(document_id(document))
                    .map(|(_, _, _, basis)| basis),
                _ => None,
            };
            if let Some(blobs) = blobs
                && (!scope.attachment_pixels() || access_epoch.is_some())
                && let Some(tx) = &self.tx
                && tx
                    .try_send(ImageLoadRequest {
                        key: key.clone(),
                        epoch: self.epoch,
                        access_epoch,
                        after_arrival: self.landed.contains(&key),
                        own_copy_basis,
                        blobs,
                    })
                    .is_ok()
            {
                self.busy = Some(key);
                break;
            }
        }
        changed
    }

    fn refresh_transfer_epochs(&mut self, workspace: &Workspace, images: &mut ImageCache) -> bool {
        self.shared_epochs.retain(|scope, _| {
            images.has_shared_holds(*scope)
                || self.transfers.has_scope(*scope)
                || self.landed.iter().any(|(pending, _)| pending == scope)
                || self.shared_retry.keys().any(|(held, _)| held == scope)
        });
        let expired: Vec<_> = self
            .shared_epochs
            .iter()
            .filter_map(|(scope, epoch)| {
                (scope_epoch(workspace, *scope) != Some(*epoch)).then_some(*scope)
            })
            .collect();
        let mut changed = false;
        for scope in expired {
            self.shared_epochs.remove(&scope);
            self.transfers.invalidate(scope);
            self.shared_retry.retain(|(held, _), _| *held != scope);
            self.landed.retain(|(held, _)| *held != scope);
            changed |= images.invalidate_shared_previews(scope, None);
        }
        changed
    }

    fn start_transfer(
        &mut self,
        workspace: &Workspace,
        key: Key,
        demand: AttachmentDemand,
    ) -> bool {
        let ImageViewScope::Shared { document, .. } = key.0 else {
            return false;
        };
        let Some(epoch) = scope_epoch(workspace, key.0) else {
            return false;
        };
        let Some(blobs) = workspace.image_blobs_for_document(document_id(document)) else {
            return false;
        };
        if self.shared_epochs.len() >= MAX_DEMAND && !self.shared_epochs.contains_key(&key.0) {
            return false;
        }
        let scope = key.0;
        if self.transfers.begin(key, self.epoch, epoch, blobs, demand) {
            self.shared_epochs.insert(scope, epoch);
            true
        } else {
            false
        }
    }

    /// Explicitly ask for a large inline picture, without affecting any
    /// other parent that happens to name these same bytes.
    pub fn show_shared(
        &mut self,
        workspace: &Workspace,
        scope: ImageViewScope,
        hash: String,
        images: &mut ImageCache,
    ) -> bool {
        if self.start_transfer(
            workspace,
            (scope, hash.clone()),
            AttachmentDemand::ShowPicture,
        ) {
            images.set_shared_transfer_hold(scope, &hash, "shared_attachment_arriving", None)
        } else {
            false
        }
    }

    fn receive_transfers(&mut self, workspace: &Workspace, images: &mut ImageCache) -> bool {
        let mut changed = false;
        for _ in 0..attachments::MAX_TRANSFERS {
            self.transfers
                .retain_holds(|(scope, hash)| images.has_shared_hold(*scope, hash));
            let Some((job, status)) = self.transfers.receive() else {
                break;
            };
            if job.epoch != self.epoch
                || scope_epoch(workspace, job.key.0) != Some(job.access_epoch)
            {
                continue;
            }
            let update = match status {
                Ok(update) => update,
                Err(error) => {
                    if !scoped_refusal_is_final(error.code())
                        && self.shared_retry.len() < MAX_DEMAND
                    {
                        self.shared_retry
                            .insert(job.key.clone(), Instant::now() + IMAGE_RETRY_EVERY);
                    }
                    changed |= images.set_shared_transfer_hold(
                        job.key.0,
                        &job.key.1,
                        "shared_preview_missing",
                        None,
                    );
                    continue;
                }
            };
            let Some((reason, size, watch)) = preview_feedback(update.status) else {
                changed |= self.accept_arrival(job.key, images);
                continue;
            };
            changed |= images.set_shared_transfer_hold(job.key.0, &job.key.1, reason, size);
            if let Some(watch) = watch
                && images.has_shared_hold(job.key.0, &job.key.1)
            {
                self.transfers
                    .retain_holds(|(scope, hash)| images.has_shared_hold(*scope, hash));
                let key = job.key.clone();
                if !self.transfers.wait(job, update.revision)
                    && watch == attachments::Watch::Active
                    && self.shared_retry.len() < MAX_DEMAND
                {
                    // Stale work can briefly occupy the bounded queue.
                    self.shared_retry
                        .insert(key, Instant::now() + IMAGE_RETRY_EVERY);
                }
            }
        }
        self.transfers.start_watch(Instant::now());
        changed
    }

    fn accept_arrival(&mut self, key: Key, images: &mut ImageCache) -> bool {
        if self.landed.len() >= MAX_DEMAND {
            return false;
        }
        self.landed.insert(key.clone());
        images.invalidate_shared_previews(key.0, Some(&key.1));
        self.prioritize(key);
        true
    }

    fn receive_own_copy(&mut self, result: ImageLoadResult, images: &mut ImageCache) -> bool {
        let (scope, hash) = result.key;
        match result.decoded {
            Ok(Some(decoded)) => images.insert_shared(scope, &hash, decoded.brush, decoded.mip),
            Ok(None) => images.set_shared_hold(scope, &hash, "shared_preview_unavailable", None),
            Err(error) if error.code() == Code::PayloadTooLarge => {
                images.set_shared_transfer_hold(scope, &hash, "shared_attachment_save", None)
            }
            Err(error) => {
                if !scoped_refusal_is_final(error.code()) && self.shared_retry.len() < MAX_DEMAND {
                    self.shared_retry
                        .insert((scope, hash.clone()), Instant::now() + IMAGE_RETRY_EVERY);
                }
                images.set_shared_hold(scope, &hash, "shared_preview_missing", None)
            }
        }
    }

    fn receive_shared(
        &mut self,
        result: ImageLoadResult,
        workspace: &Workspace,
        images: &mut ImageCache,
    ) -> bool {
        let arrived = self.landed.remove(&result.key);
        let (scope, hash) = result.key;
        match result.decoded {
            Ok(Some(decoded)) => images.insert_shared(scope, &hash, decoded.brush, decoded.mip),
            Ok(None) => images.set_shared_hold(scope, &hash, "shared_preview_unavailable", None),
            Err(error) if error.code() == Code::PayloadTooLarge => {
                images.set_shared_transfer_hold(scope, &hash, "shared_attachment_save", None)
            }
            Err(error) if scoped_refusal_is_final(error.code()) => {
                let key = (scope, hash.clone());
                let should_request = !arrived
                    && matches!(error.code(), Code::BlobNotFound | Code::Forbidden)
                    && self.transfers.available()
                    && attachment_scope(&key).is_some();
                let requested = should_request
                    && self.start_transfer(
                        workspace,
                        key.clone(),
                        AttachmentDemand::BackgroundPicture,
                    );
                let deferred = should_request && !requested && self.shared_retry.len() < MAX_DEMAND;
                if deferred {
                    self.shared_retry
                        .insert(key, Instant::now() + IMAGE_RETRY_EVERY);
                }
                let reason = if requested || deferred {
                    "shared_attachment_arriving"
                } else {
                    "shared_preview_missing"
                };
                images.set_shared_hold(scope, &hash, reason, None)
            }
            Err(_) => {
                if self.shared_retry.len() < MAX_DEMAND {
                    self.shared_retry
                        .insert((scope, hash.clone()), Instant::now() + IMAGE_RETRY_EVERY);
                }
                images.set_shared_hold(scope, &hash, "shared_preview_missing", None)
            }
        }
    }

    fn receive_private(
        &mut self,
        workspace: WorkspaceId,
        hash: String,
        shared: bool,
        decoded: Result<Option<Decoded>, Error>,
        current: WorkspaceId,
        images: &mut ImageCache,
    ) -> bool {
        let key = (workspace, hash.clone());
        if workspace != current && decoded.is_err() {
            return false;
        }
        match decoded {
            Ok(Some(decoded)) => {
                self.retry.remove(&key);
                images.insert(workspace.as_uuid().as_u128(), &hash, decoded.brush);
                if let Some(mip) = decoded.mip {
                    images.insert_mip(&hash, SHARED_DISPLAY_MIP, mip);
                }
                true
            }
            Ok(None) => {
                self.retry.remove(&key);
                images.set_hold(&hash, Some("shared_preview_unavailable"))
            }
            Err(error) if error.code() == Code::PayloadTooLarge => {
                self.retry.remove(&key);
                images.set_hold(&hash, Some("shared_preview_too_large"))
            }
            Err(error) if error.code() == Code::SharedWorkspaceUnsupported => {
                self.retry.remove(&key);
                false
            }
            // **A scoped read's refusal is its answer, too.** Nothing hydrates
            // behind it: a pair outside the sealed list stays refused, bytes
            // this device does not hold do not arrive by asking again, and an
            // older Store without the route will not grow one. Only a Store
            // that could not be reached is worth another try. The placeholder
            // keeps what it says today.
            Err(error) if shared && scoped_refusal_is_final(error.code()) => {
                self.retry.remove(&key);
                false
            }
            Err(error) => {
                // The Store's hydration request can fail before a peer is
                // connected. Remember this one address so a reconnect retries
                // it without requiring a document edit or reopen.
                if self.retry.len() < MAX_DEMAND {
                    self.retry.insert(key);
                }
                self.retry_due = Some(Instant::now() + IMAGE_RETRY_EVERY);
                // **The reason, whatever it turns out to be** (D259). The
                // Store carries the blob engine's own hold beside its code
                // precisely so the placeholder does not have to guess, and a
                // hold that is not recorded is a placeholder back to saying
                // rung 1's peer sentence about a Workspace that was never
                // switched on for Cloud.
                //
                // Recorded before the peer branch below, because both can be
                // true at once and the answers are not exclusive: a hold is
                // *why nothing is being fetched*, and the names are *who
                // would have it*. `set_hold` answers whether anything moved,
                // so the retry cadence re-reporting the same hold every few
                // seconds is not a redraw.
                let hold_changed = images.set_hold(&hash, error.hold());
                // A parked hydration names the devices it waits for; the
                // placeholder shows them. Only a change is news — the retry
                // cadence re-reports the same park every few seconds.
                if error.code() == Code::BlobWaitingForPeer
                    && !error.waiting_on().is_empty()
                    && images.pending(&hash) != Some(error.waiting_on())
                {
                    images.set_pending(&hash, error.waiting_on().to_vec());
                    // The placeholder's words changed: that is a redraw, the
                    // same as pixels landing.
                    return true;
                }
                if hold_changed {
                    return true;
                }
                // A definitive miss is not a wait: nobody authorized holds
                // the bytes and nobody offline could bring them, so the
                // placeholder must stop claiming otherwise. Anything else
                // (a timeout, a transient store failure) keeps the names —
                // it is still plausibly waiting.
                if error.code() == Code::BlobNotFound && images.clear_pending(&hash) {
                    return true;
                }
                false
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        let (_results, rx) = mpsc::channel();
        Self::new(None, rx, attachments::Transfers::disabled())
    }

    #[cfg(test)]
    pub(crate) fn receive_for_test(
        &mut self,
        workspace: WorkspaceId,
        hash: &str,
        bytes: Result<Vec<u8>, Error>,
        current: WorkspaceId,
        images: &mut ImageCache,
    ) -> bool {
        self.receive_scoped_for_test(workspace, hash, false, bytes, current, images)
    }

    #[cfg(test)]
    pub(crate) fn receive_scoped_for_test(
        &mut self,
        workspace: WorkspaceId,
        hash: &str,
        shared: bool,
        bytes: Result<Vec<u8>, Error>,
        current: WorkspaceId,
        images: &mut ImageCache,
    ) -> bool {
        self.receive_private(
            workspace,
            hash.to_owned(),
            shared,
            bytes.map(|bytes| private_decode(&bytes)),
            current,
            images,
        )
    }
}

fn preview_feedback(
    status: AttachmentStatus,
) -> Option<(&'static str, Option<u64>, Option<attachments::Watch>)> {
    use attachments::Watch;
    Some(match status {
        AttachmentStatus::Available { size } if size > INPUT_LIMIT as u64 => {
            ("shared_attachment_save", Some(size), None)
        }
        AttachmentStatus::Available { .. } => return None,
        AttachmentStatus::Queued
        | AttachmentStatus::Arriving
        | AttachmentStatus::Receiving { .. } => {
            ("shared_attachment_arriving", None, Some(Watch::Active))
        }
        AttachmentStatus::LargePicture { size } if size <= INPUT_LIMIT as u64 => {
            ("shared_attachment_show", Some(size), None)
        }
        AttachmentStatus::LargePicture { size } => ("shared_attachment_save", Some(size), None),
        AttachmentStatus::WorkspaceBudget => (
            "shared_attachment_workspace_budget",
            None,
            Some(Watch::Standby),
        ),
        AttachmentStatus::FreeSpace => ("shared_attachment_free_space", None, Some(Watch::Standby)),
        AttachmentStatus::Unavailable => ("shared_preview_missing", None, Some(Watch::Standby)),
    })
}

fn scope_epoch(workspace: &Workspace, scope: ImageViewScope) -> Option<u64> {
    let document = match scope {
        ImageViewScope::Shared { document, .. } | ImageViewScope::OwnCopy { document, .. } => {
            document_id(document)
        }
        _ => return None,
    };
    if view_scope(workspace, document) != scope {
        return None;
    }
    match scope {
        ImageViewScope::OwnCopy { access_epoch, .. } => Some(access_epoch),
        _ => workspace.attachment_access_epoch(document),
    }
}

/// Whether a scoped read's refusal stands however often it is asked: every
/// answer but a Store that could not be reached, failed for a moment, or
/// raced with a concurrent workspace/document cut.
fn scoped_refusal_is_final(code: Code) -> bool {
    !matches!(
        code,
        Code::StoreUnreachable | Code::StorageFailed | Code::Internal | Code::IdempotencyConflict
    )
}

#[cfg(test)]
mod tests;
