// SPDX-License-Identifier: MPL-2.0
//! Window-lifetime decisions for Profile creation continuations.
//!
//! Retry ownership is process memory, keyed by the originating window and the
//! proposed Profile of the form that submitted it, and measured against the
//! [`CreationGeneration`]. Ending it never cancels a submitted operation or
//! removes what the Store already saved; it only stops this window from
//! retrying or navigating on that operation's behalf. `App` carries out what
//! these objects decide and holds no ownership state of its own.
use super::*;

/// The one counter creation ownership is measured against: ordinary
/// workspace creations and embedded Profile creations alike.
///
/// **Only [`switch_step`] moves it**, and only when it replaces the open
/// Profile: the swap and the move are one call, so they cannot be
/// separated. Starting an asynchronous switch, a switch that fails to open,
/// and a switch that is cancelled leave the open Profile — and so every
/// creation owned under it — exactly as it was. A return to the same Profile
/// is still a replacement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CreationGeneration(u64);

impl CreationGeneration {
    pub(super) fn get(self) -> u64 {
        self.0
    }

    // Private: reached only through `switch_step`.
    fn profile_replaced(&mut self) {
        self.0 = self.0.wrapping_add(1);
    }
}

/// A step of a Profile switch, as `App` reaches it.
pub(super) enum SwitchStep<P> {
    /// An asynchronous open began (`begin_profile_switch`).
    Began,
    /// The open failed, or found no such Profile.
    Failed,
    /// The wait was abandoned (another switch, or its window closed).
    Cancelled,
    /// The incoming Profile opened and is installed now.
    Opened(P),
}

/// **The only way the open Profile is replaced.** `Opened` swaps `open` for
/// the incoming Profile and moves the generation in the same call, and
/// returns the outgoing Profile; every other step changes nothing.
pub(super) fn switch_step<P>(
    open: &mut P,
    generation: &mut CreationGeneration,
    step: SwitchStep<P>,
) -> Option<P> {
    match step {
        SwitchStep::Began | SwitchStep::Failed | SwitchStep::Cancelled => None,
        SwitchStep::Opened(incoming) => {
            generation.profile_replaced();
            Some(std::mem::replace(open, incoming))
        }
    }
}

/// How a form that submitted a request must look once creation could not be
/// confirmed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Unresolved {
    /// Nothing could have reached the Store: the form stays editable.
    Editable,
    /// RequiredIssuer: *Retry this creation* replays the identical operation.
    Exact,
    /// LegacyUnsealed: the existing narrower same-Profile retry, no promise
    /// of the exact result.
    Limited,
    /// Possibly submitted, but the prepared attempt is not known here, so no
    /// retry is honest. The mode is never guessed.
    Lost,
}

impl Unresolved {
    /// `submitted` is whether a POST could have reached the Store, for this
    /// attempt or any earlier one of the same operation.
    pub(super) fn of(
        request: Option<&koru_api_client::CreateProfileWithWorkspace>,
        submitted: bool,
    ) -> Self {
        if !submitted {
            return Self::Editable;
        }
        match request.and_then(|request| request.creation.as_ref()) {
            Some(koru_api_client::CreationAttempt::RequiredIssuer { .. }) => Self::Exact,
            Some(koru_api_client::CreationAttempt::LegacyUnsealed) => Self::Limited,
            None => Self::Lost,
        }
    }

    /// Show this state on a first-run or embedded form.
    pub(super) fn show(self, form: &mut crate::onboarding::OnboardingView, message: &str) {
        match self {
            Self::Editable => form.creation_failed(message),
            Self::Exact => form.creation_uncertain(true, message),
            Self::Limited => form.creation_uncertain(false, message),
            Self::Lost => form.creation_retry_lost(message),
        }
    }

    /// The same state, through a window's view, fenced by the form's
    /// proposed Profile.
    pub(super) fn show_in(
        self,
        view: &mut impl View,
        profile: koru_core::ProfileId,
        message: &str,
    ) -> bool {
        match self {
            Self::Editable => view.connected_profile_creation_failed(profile, message),
            Self::Exact => view.connected_profile_creation_uncertain(profile, true, message),
            Self::Limited => view.connected_profile_creation_uncertain(profile, false, message),
            Self::Lost => view.connected_profile_creation_retry_lost(profile, message),
        }
    }

    pub(super) fn retained(self) -> bool {
        matches!(self, Self::Exact | Self::Limited)
    }
}

/// The first-run Welcome window's whole retry ownership: one form, one
/// retained request. Record an unconfirmed result on it — retain exactly
/// the submitted request when it may be retried, freeze the form, and never
/// guess a mode the request does not carry. A result for a form that has
/// since started over (another proposed Profile) changes nothing.
pub(super) fn first_run_unconfirmed(
    form: &mut crate::onboarding::OnboardingView,
    retained: &mut Option<koru_api_client::CreateProfileWithWorkspace>,
    request: koru_api_client::CreateProfileWithWorkspace,
    submitted: bool,
    message: &str,
) {
    if request.id.as_uuid() != form.proposed_profile().as_uuid() {
        return;
    }
    let state = Unresolved::of(Some(&request), submitted);
    *retained = state.retained().then_some(request);
    state.show(form, message);
}

/// What a first-run retry token may publish: the retained request and the
/// submitted action, both for this proposed Profile, or nothing — which
/// refuses the retry rather than starting a fresh creation.
pub(super) fn first_run_retry(
    form: &crate::onboarding::OnboardingView,
    retained: Option<&koru_api_client::CreateProfileWithWorkspace>,
    id: koru_core::ProfileId,
) -> Option<(
    koru_api_client::CreateProfileWithWorkspace,
    crate::onboarding::Action,
)> {
    let request = retained
        .filter(|request| request.id.as_uuid() == id.as_uuid() && request.creation.is_some())?
        .clone();
    Some((request, form.submitted_creation(id)?))
}

/// What a form whose continuation was retired shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Shown {
    /// Not known to be saved: *can no longer be retried here*, Start over.
    RetryLost,
    /// The Store saved the Profile. Never Start over, which would mint a
    /// second Profile: the form points at Manage Profiles instead.
    Saved,
}

impl Shown {
    pub(super) fn show_in(self, view: &mut impl View, profile: koru_core::ProfileId) -> bool {
        match self {
            Self::RetryLost => view.connected_profile_creation_retry_lost(profile, ""),
            Self::Saved => view.connected_profile_creation_saved(profile),
        }
    }
}

/// A continuation that lost its owner, and what its form must show.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Retired {
    pub source: WindowId,
    pub profile: koru_core::ProfileId,
    pub shown: Shown,
}

/// What a worker result, a pause or a finish may do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Verdict {
    /// Not the running continuation: change nothing.
    Ignore,
    /// The continuation lost its owner and has ended; show this.
    Retire(Retired),
    /// Still owned: carry the result out in its own window.
    Proceed,
}

/// What a submission from an embedded form may do.
#[derive(Debug)]
pub(super) enum Start {
    /// Another creation, or a Profile opening, holds the continuation. The
    /// form returns to the state it was in; nothing is recorded.
    Busy,
    /// A retry whose request is missing or stale, or a fresh submission
    /// reusing an unresolved proposed Profile. Never a fresh creation.
    Refused,
    /// A fresh form: build its request from the draft.
    Fresh,
    /// Publish exactly this retained request again.
    Retry(koru_api_client::CreateProfileWithWorkspace),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Current {
    source: WindowId,
    generation: u64,
    profile: koru_core::ProfileId,
    /// The Store acknowledged the Profile. From here no state of the form
    /// may lead back to a fresh creation.
    durable: bool,
}

/// Every embedded Profile creation's ownership, for the whole process.
#[derive(Default)]
pub(super) struct ProfileCreations {
    /// Requests that may be retried, per originating window **and** form
    /// (its proposed Profile), so a second form in the same window — a
    /// parked account scope, another Manage tab — cannot erase the first.
    retries: HashMap<
        (WindowId, koru_core::ProfileId),
        (u64, koru_api_client::CreateProfileWithWorkspace),
    >,
    /// The one creation whose continuation is running.
    current: Option<Current>,
}

impl ProfileCreations {
    /// Forget retry ownership whose Profile generation ended or whose window
    /// or form is gone. Never touches the running continuation, which is
    /// decided where its own events arrive.
    pub(super) fn prune(
        &mut self,
        generation: u64,
        mut form_present: impl FnMut(WindowId, koru_core::ProfileId) -> bool,
    ) {
        self.retries.retain(|(source, profile), (origin, _)| {
            *origin == generation && form_present(*source, *profile)
        });
    }

    pub(super) fn start(
        &mut self,
        source: WindowId,
        generation: u64,
        profile: koru_core::ProfileId,
        retry: bool,
        profile_opening: bool,
    ) -> Start {
        if self.current.is_some() || profile_opening {
            return Start::Busy;
        }
        let retained = self
            .retries
            .get(&(source, profile))
            .filter(|(origin, request)| *origin == generation && request.creation.is_some())
            .map(|(_, request)| request.clone());
        let start = match (retry, retained) {
            (true, Some(request)) => Start::Retry(request),
            (true, None) => Start::Refused,
            // A fresh submission cannot reuse an unresolved proposed Profile.
            (false, _) if self.retries.contains_key(&(source, profile)) => Start::Refused,
            (false, _) => Start::Fresh,
        };
        if matches!(start, Start::Fresh | Start::Retry(_)) {
            self.current = Some(Current {
                source,
                generation,
                profile,
                durable: false,
            });
        }
        start
    }

    /// The worker could not start: nothing new was submitted, and a retry's
    /// request stays retained.
    pub(super) fn start_failed(&mut self) {
        self.current = None;
    }

    /// Whether a worker's result belongs to the running continuation at all.
    pub(super) fn is_current(
        &self,
        source: WindowId,
        generation: u64,
        profile: koru_core::ProfileId,
    ) -> bool {
        self.current.is_some_and(|current| {
            (current.source, current.generation, current.profile) == (source, generation, profile)
        })
    }

    /// Whether the running continuation may still act on its window: same
    /// window, same generation `now`, and the form that submitted it still
    /// shown there. Never another window.
    pub(super) fn owns(
        &self,
        now: u64,
        form_present: impl FnOnce(WindowId, koru_core::ProfileId) -> bool,
    ) -> bool {
        self.current.is_some_and(|current| {
            current.generation == now && form_present(current.source, current.profile)
        })
    }

    pub(super) fn current(&self) -> Option<(WindowId, koru_core::ProfileId)> {
        self.current
            .map(|current| (current.source, current.profile))
    }

    /// An owned, unconfirmed result. The continuation ends; exactly what may
    /// be retried is retained for its form.
    pub(super) fn unconfirmed(
        &mut self,
        request: koru_api_client::CreateProfileWithWorkspace,
        submitted: bool,
    ) -> Unresolved {
        let state = Unresolved::of(Some(&request), submitted);
        let Some(current) = self.current.take() else {
            return state;
        };
        let key = (current.source, current.profile);
        if state.retained() {
            self.retries.insert(key, (current.generation, request));
        } else {
            self.retries.remove(&key);
        }
        state
    }

    /// An owned result that published nothing (refused before publication,
    /// or the submitted Profile already exists). The continuation ends.
    pub(super) fn settled_unpublished(&mut self, profile_exists: bool) {
        if let Some(current) = self.current.take()
            && profile_exists
        {
            self.retries.remove(&(current.source, current.profile));
        }
    }

    /// The Store acknowledged the Profile.
    pub(super) fn saved(&mut self) {
        if let Some(current) = self.current.as_mut() {
            current.durable = true;
            self.retries.remove(&(current.source, current.profile));
        }
    }

    /// End the continuation that lost its owner, and say what its form
    /// shows: a saved Profile never offers Start over.
    pub(super) fn retire(&mut self) -> Option<Retired> {
        let current = self.current.take()?;
        self.retries.remove(&(current.source, current.profile));
        Some(Retired {
            source: current.source,
            profile: current.profile,
            shown: if current.durable {
                Shown::Saved
            } else {
                Shown::RetryLost
            },
        })
    }

    /// The continuation completed in its own window.
    pub(super) fn finished(&mut self) {
        self.current = None;
    }

    /// **A worker result arrived.** The whole decision, in the order that
    /// keeps a saved Profile from ever offering Start over: a result of
    /// another operation is ignored; an `Opened` (`durable`) result is marked
    /// saved first; only then is ownership judged, so a continuation that
    /// lost its window, generation or form retires as [`Shown::Saved`].
    pub(super) fn on_result(
        &mut self,
        source: WindowId,
        generation: u64,
        profile: koru_core::ProfileId,
        durable: bool,
        now: u64,
        form_present: impl FnOnce(WindowId, koru_core::ProfileId) -> bool,
    ) -> Verdict {
        if !self.is_current(source, generation, profile) {
            return Verdict::Ignore;
        }
        if durable {
            self.saved();
        }
        self.unless_owned(now, form_present)
    }

    /// The continuation is about to pause for its account owner, or to
    /// finish. Both happen only after the Store saved the Profile, so a lost
    /// owner retires as saved.
    pub(super) fn on_continue(
        &mut self,
        now: u64,
        form_present: impl FnOnce(WindowId, koru_core::ProfileId) -> bool,
    ) -> Verdict {
        if self.current.is_none() {
            return Verdict::Ignore;
        }
        self.saved();
        self.unless_owned(now, form_present)
    }

    /// Asked on every pass of the event loop. A continuation paused for its
    /// account owner has no event of its own to come back on; once its form
    /// is closed (or its window or generation is gone) it retires as saved
    /// instead of holding every later creation as busy. Any other stage
    /// waits for its own event.
    pub(super) fn on_idle(
        &mut self,
        paused: bool,
        now: u64,
        form_present: impl FnOnce(WindowId, koru_core::ProfileId) -> bool,
    ) -> Option<Retired> {
        if !paused || self.current.is_none() {
            return None;
        }
        self.saved();
        match self.unless_owned(now, form_present) {
            Verdict::Retire(retired) => Some(retired),
            Verdict::Ignore | Verdict::Proceed => None,
        }
    }

    /// The final switch to the saved Profile failed. The continuation ends
    /// here as saved — never Start over, never busy for later creations; the
    /// Profile is opened by its id from Manage Profiles.
    pub(super) fn final_switch_failed(&mut self) -> Option<Retired> {
        self.saved();
        self.retire()
    }

    fn unless_owned(
        &mut self,
        now: u64,
        form_present: impl FnOnce(WindowId, koru_core::ProfileId) -> bool,
    ) -> Verdict {
        if self.owns(now, form_present) {
            Verdict::Proceed
        } else {
            self.retire().map_or(Verdict::Ignore, Verdict::Retire)
        }
    }

    #[cfg(test)]
    fn retained(&self, source: WindowId, profile: koru_core::ProfileId) -> bool {
        self.retries.contains_key(&(source, profile))
    }
}

#[cfg(test)]
mod tests;
