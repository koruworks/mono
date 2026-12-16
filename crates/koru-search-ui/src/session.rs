// SPDX-License-Identifier: MPL-2.0

//! What a search remembers until Koru is closed.

use crate::*;

pub(crate) fn initial_session_state() -> state::SearchSessionState {
    // Unit tests construct many independent surfaces on reused worker threads;
    // keep those fixtures isolated while the production app restores the
    // process-local session state.
    #[cfg(test)]
    {
        state::SearchSessionState::default()
    }
    #[cfg(not(test))]
    {
        state::search_session()
    }
}

pub(crate) fn remember_session_query(query: &str) {
    #[cfg(not(test))]
    state::remember_query(query);
    #[cfg(test)]
    let _ = query;
}

pub(crate) fn remember_session_sort(sort: SearchSort) {
    #[cfg(not(test))]
    state::remember_sort(sort);
    #[cfg(test)]
    let _ = sort;
}

pub(crate) fn remember_session_profile(profile: Option<ProfileId>) {
    #[cfg(not(test))]
    state::remember_profile(profile.map(|id| id.to_storage()).as_deref());
    #[cfg(test)]
    let _ = profile;
}

pub(crate) fn remember_session_selection(selection: Option<state::SearchSessionSelection>) {
    #[cfg(not(test))]
    state::remember_selection(selection);
    #[cfg(test)]
    let _ = selection;
}

pub(crate) fn remember_session_include_ai(include_ai: bool) {
    state::remember_include_ai(include_ai);
}
