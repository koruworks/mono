// SPDX-License-Identifier: MPL-2.0
//! Small window-lifetime decisions shared by Profile creation continuations.
//!
//! Retry ownership is process memory, keyed by the originating window and
//! Profile generation, and names the proposed Profile of the form that
//! submitted it. Ending it never cancels a submitted operation or removes what
//! the Store already saved; it only stops this window from retrying or
//! navigating on that operation's behalf.
use super::*;

pub(super) type ProfileRetries =
    HashMap<WindowId, (u64, koru_api_client::CreateProfileWithWorkspace)>;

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

/// What a submission from `source` may publish: the retained request of a
/// retry, or `None` for a fresh form. `Err` refuses: a retry whose request is
/// missing or stale never becomes a fresh creation, and a fresh submission
/// cannot reuse the proposed Profile of an unresolved one.
pub(super) fn retained_profile(
    retries: &mut ProfileRetries,
    source: WindowId,
    generation: u64,
    profile: koru_core::ProfileId,
    retry: bool,
) -> Result<Option<koru_api_client::CreateProfileWithWorkspace>, ()> {
    if let Some((origin, request)) = retries.get(&source)
        && *origin == generation
        && request.id.as_uuid() == profile.as_uuid()
        && request.creation.is_some()
        && retry
    {
        return Ok(Some(request.clone()));
    }
    if retry {
        return Err(());
    }
    if retries
        .get(&source)
        .is_some_and(|(_, request)| request.id.as_uuid() == profile.as_uuid())
    {
        return Err(());
    }
    // A fresh form in this window replaced the unresolved one (Start over or
    // close and reopen). Only this window's request is abandoned.
    retries.remove(&source);
    Ok(None)
}

/// The state a form returns to when its submission is refused because
/// another creation is busy. Its own retained request, if any, stays frozen.
pub(super) fn busy_state(
    retries: &ProfileRetries,
    source: WindowId,
    generation: u64,
    profile: koru_core::ProfileId,
    retry: bool,
) -> Unresolved {
    match retries.get(&source) {
        Some((origin, request))
            if *origin == generation && request.id.as_uuid() == profile.as_uuid() =>
        {
            Unresolved::of(Some(request), true)
        }
        _ if retry => Unresolved::Lost,
        _ => Unresolved::Editable,
    }
}

/// Record an unconfirmed result on its owner: retain exactly what may be
/// retried, and forget nothing another window owns.
pub(super) fn record_unconfirmed(
    retries: &mut ProfileRetries,
    source: WindowId,
    generation: u64,
    request: koru_api_client::CreateProfileWithWorkspace,
    submitted: bool,
) -> Unresolved {
    let state = Unresolved::of(Some(&request), submitted);
    if state.retained() {
        retries.insert(source, (generation, request));
    } else if retries
        .get(&source)
        .is_some_and(|(_, retained)| retained.id == request.id)
    {
        retries.remove(&source);
    }
    state
}

/// Drop retry ownership whose window closed or whose Profile generation ended.
pub(super) fn prune_profile_retries(
    retries: &mut ProfileRetries,
    generation: u64,
    window_exists: impl Fn(WindowId) -> bool,
) {
    retries.retain(|source, (origin, _)| *origin == generation && window_exists(*source));
}

/// Where a connected creation's UI continuation may land: only its
/// originating live window, in its originating Profile generation, while
/// that window still shows the form that proposed `profile`. Never another
/// window.
pub(super) fn connected_target(
    origin: Option<(WindowId, u64, koru_core::ProfileId)>,
    source: WindowId,
    generation: u64,
    profile: koru_core::ProfileId,
    window_exists: bool,
    form_present: bool,
) -> Option<WindowId> {
    (origin == Some((source, generation, profile)) && window_exists && form_present)
        .then_some(source)
}

#[cfg(test)]
mod tests;
