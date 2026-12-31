// SPDX-License-Identifier: MPL-2.0
//! What a Bot's move to a Pod depends on, against what the Pod has verified.
//!
//! A Pod reports, for each agent, the kinds of work it has verified that
//! agent for: chat with its owner, Rooms, Routines. A Bot that has Routines
//! depends on the last, a Bot in a Room on the second, and every Bot on the
//! first. A move that depends on something the Pod has not verified is
//! stopped here, in the picker, before the Bot's conversation or Routines
//! are read for sending.
//!
//! A Pod that reports nothing (an older Pod, or a service that does not say)
//! is not judged here for an agent such a Pod could have been built with
//! ([`BEFORE_REPORTS`]). It is asked when the session is opened, which is
//! also before anything is sent, and its refusal is shown as one. For any
//! later agent, a Pod that reports nothing has verified nothing.
use koru_agent_wire::{BotPod, PodProviderCapability};
use koru_i18n::Key;

#[cfg(test)]
mod tests;

/// The agents a Pod could run before Pods reported what they had verified.
///
/// A Pod that reports nothing is an older Pod, or one listed by a service
/// that does not pass the report on. It may well run one of these five, so
/// for them it is asked rather than judged. It cannot run an agent that was
/// added after Pods began to report: a Pod built with one says so. So this
/// list is closed. An agent added to Koru from now on is **not** added
/// here, and a Pod that reports nothing is never offered to a Bot that
/// runs it. Muse is the first.
const BEFORE_REPORTS: [&str; 5] = ["grok", "claude", "codex", "antigravity", "opencode"];

/// What one Bot needs a Pod to have verified its agent for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::mainview) struct Depends<'a> {
    /// The Bot's agent, as a Pod names it.
    pub agent: &'a str,
    /// The Bot has Routines that would move with it.
    pub routines: bool,
    /// The Bot is in a Room.
    pub rooms: bool,
}

/// The first thing this move depends on that the Pod has not verified.
pub(super) fn missing(pod: &BotPod, depends: Depends<'_>) -> Option<PodProviderCapability> {
    let reported = &pod.verified_provider_capabilities;
    if reported.is_empty() && BEFORE_REPORTS.contains(&depends.agent) {
        return None;
    }
    let verified = reported.get(depends.agent).map_or(&[][..], Vec::as_slice);
    [
        (true, PodProviderCapability::DirectChat),
        (depends.routines, PodProviderCapability::Routine),
        (depends.rooms, PodProviderCapability::Room),
    ]
    .into_iter()
    .find_map(|(needed, capability)| {
        (needed && !verified.contains(&capability)).then_some(capability)
    })
}

/// The sentence that says why, with the Pod's name in it.
pub(super) fn explanation(capability: PodProviderCapability) -> Key {
    match capability {
        PodProviderCapability::DirectChat => Key::CloudMoveUnverifiedChat,
        PodProviderCapability::Routine => Key::CloudMoveUnverifiedRoutines,
        PodProviderCapability::Room => Key::CloudMoveUnverifiedRooms,
    }
}

/// Whether a Pod sleeps or is on its way up. It is listed and cannot be
/// chosen: nothing here wakes a Pod.
pub(in crate::mainview) fn resting(pod: &BotPod) -> bool {
    matches!(pod.status.as_str(), "sleeping" | "waking")
}
