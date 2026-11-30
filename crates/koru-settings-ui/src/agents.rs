// SPDX-License-Identifier: MPL-2.0

//! **Coding → Agent runtimes**: which coding agents Koru shows, whether
//! their CLIs are ready, and where a new chat starts.
//!
//! The *Default agent* card first — *Auto* and one chip per agent that is on,
//! each with its mark, and a note when the chosen agent cannot be had. Then
//! the *Default permission for new chats* card — two segmented controls, the
//! supported agents' *Manual · Auto · Yolo* and the other agents' *Manual ·
//! Yolo*, and a sentence saying plainly what each means. Then one row per
//! agent the host lists — its brand mark and name, its status in plain words,
//! a *Setup guide ↗* link, an *Install* button when the agent (or the program
//! its chats run through) is missing and the host knows the vendor's install
//! command, an *Update* button when its CLI is behind its channel, and its
//! switch — under a card that says what a
//! switch does and offers *Refresh status*, and a title that offers *Restore
//! defaults*. The host owns everything here (the agent list, the existing
//! readiness checks, the stored settings), so every press is a
//! [`Request`](crate::Request) and the page only draws what it was given.

use koru_i18n::{Key, Lang, t};
use koru_settings::AgentPermission;

use crate::action::Action;
use crate::page::Builder;
use crate::state::{AgentAccounts, AgentDefaults, AgentProviderRow};

/// Lay the page's content out under its title.
pub(crate) fn lay_out(
    b: &mut Builder<'_>,
    lang: Lang,
    rows: &[AgentProviderRow],
    defaults: &AgentDefaults,
    accounts: &[AgentAccounts],
) {
    default_agent(b, lang, rows, defaults);
    permissions(b, lang, defaults);
    for agent in accounts {
        agent_accounts(b, lang, agent);
    }
    let on = rows.iter().filter(|row| row.on).count();
    b.caption_with_link(
        t(lang, Key::SettingsEnabledAgents),
        t(lang, Key::SettingsRefreshAgentStatus),
        Action::RefreshAgentStatus,
    );
    b.card(None);
    b.row_text(
        &koru_i18n::fill(
            t(lang, Key::SettingsAgentsEnabledCount),
            &[&on.to_string(), &rows.len().to_string()],
        ),
        Some(t(lang, Key::SettingsEnabledAgentsHint)),
    );
    for (index, row) in rows.iter().enumerate() {
        b.next_row_draggable(index);
        b.next_row_mark(&row.key);
        if let Some(guide) = row.guide {
            b.next_row_link(
                t(lang, Key::SettingsAgentSetupGuide),
                Action::AgentGuide(guide),
            );
        }
        let status = status_words(lang, row);
        let switch = Action::AgentEnabled(row.key.clone(), !row.on);
        // *Install* only where the host knows the vendor's command and the
        // status says something is missing; it sits before the switch, so
        // every switch on the page stays at the card's right edge.
        if row.install {
            b.row_button_toggle(
                &row.name,
                Some(&status),
                (
                    t(lang, Key::SettingsAgentInstall),
                    Action::InstallAgent(row.key.clone()),
                ),
                row.on,
                switch,
            );
        } else if row.update.as_ref().is_some_and(|update| !update.running) {
            // *Update* sits where *Install* does, for the same reason. An
            // agent that is missing is offered *Install* instead: there is
            // nothing of it here to update.
            b.row_button_toggle(
                &row.name,
                Some(&status),
                (
                    t(lang, Key::AgentCliUpdate),
                    Action::UpdateAgent(row.key.clone()),
                ),
                row.on,
                switch,
            );
        } else {
            b.row_toggle(&row.name, Some(&status), row.on, switch);
        }
    }
    b.note(&order_hint(lang));
}

/// **An agent's accounts** (docs/features/agent-accounts): the person's own
/// login, each account added in Koru — the active one says so, the others
/// offer *Use* — and *Add account*. An account whose login is gone offers
/// *Sign in again*; every added account offers *Remove*.
fn agent_accounts(b: &mut Builder<'_>, lang: Lang, agent: &AgentAccounts) {
    b.card(Some(&koru_i18n::fill(
        t(lang, Key::AgentAccountsCaption),
        &[&agent.name],
    )));
    b.row_text(t(lang, Key::AgentAccountsHint), None);
    for row in &agent.rows {
        let use_it = Action::UseAgentAccount(agent.key.clone(), row.id.clone());
        match &row.id {
            None if row.active => b.row_text(&row.label, Some(&row.detail)),
            None => b.row_button(
                &row.label,
                Some(&row.detail),
                use_it,
                t(lang, Key::AgentAccountUse),
            ),
            Some(id) => {
                let remove = (
                    t(lang, Key::AgentAccountRemove),
                    Action::RemoveAgentAccount(id.clone()),
                );
                if row.needs_sign_in {
                    b.row_text_buttons(
                        &row.label,
                        Some(&row.detail),
                        (
                            t(lang, Key::AgentAccountSignInAgain),
                            Action::SignInAgentAccount(id.clone()),
                        ),
                        remove,
                    );
                } else if row.usable && !row.active {
                    b.row_text_buttons(
                        &row.label,
                        Some(&row.detail),
                        (t(lang, Key::AgentAccountUse), use_it),
                        remove,
                    );
                } else {
                    b.row_text_button(&row.label, Some(&row.detail), remove.1, remove.0);
                }
            }
        }
    }
    b.row_button(
        t(lang, Key::AgentAccountAdd),
        Some(&koru_i18n::fill(
            t(lang, Key::AgentAccountAddHint),
            &[&agent.name],
        )),
        Action::AddAgentAccount(agent.key.clone()),
        t(lang, Key::AgentAccountAdd),
    );
}

/// The row's sentence: its readiness, and — when its CLI is behind its
/// channel — that an update is there, or that one is running.
fn status_words(lang: Lang, row: &AgentProviderRow) -> String {
    let status = row.status.words(lang);
    match &row.update {
        Some(update) if update.running => {
            koru_i18n::fill(t(lang, Key::AgentCliUpdating), &[&row.name])
        }
        Some(update) => koru_i18n::fill(
            t(lang, Key::SettingsAgentStatusDetail),
            &[
                &status,
                &koru_i18n::fill(
                    t(lang, Key::SettingsAgentUpdateAvailable),
                    &[&update.installed, &update.latest],
                ),
            ],
        ),
        None => status,
    }
}

/// How to move an agent: by its handle, or with the move chords the editor's
/// blocks use — named through the shortcut registry, and left out when the
/// person has turned chord hints off.
fn order_hint(lang: Lang) -> String {
    let chord = |id| koru_keys::show_hint(id, koru_keys::Section::Guide);
    match (
        chord(koru_keys::ShortcutId::MoveRowUp),
        chord(koru_keys::ShortcutId::MoveRowDown),
    ) {
        (Some(up), Some(down)) => {
            koru_i18n::fill(t(lang, Key::SettingsAgentOrderHint), &[&up, &down])
        }
        _ => t(lang, Key::SettingsAgentOrderHintNoKeys).to_owned(),
    }
}

/// **Default agent**: *Auto* — the last agent used — and one chip per agent
/// that is on, in the page's order, each with its mark. The chosen agent's
/// chip is the selected one; with none, or one that is turned off and so has
/// no chip, *Auto* is. The host's note says when the choice falls back.
fn default_agent(
    b: &mut Builder<'_>,
    lang: Lang,
    rows: &[AgentProviderRow],
    defaults: &AgentDefaults,
) {
    let chosen = defaults
        .agent
        .as_deref()
        .filter(|key| rows.iter().any(|row| row.on && row.key == *key));
    let mut chips = vec![(
        Action::DefaultAgent(None),
        t(lang, Key::SettingsDefaultAgentAuto).to_owned(),
        None,
        chosen.is_none(),
    )];
    chips.extend(rows.iter().filter(|row| row.on).map(|row| {
        (
            Action::DefaultAgent(Some(row.key.clone())),
            row.name.clone(),
            Some(row.key.clone()),
            chosen == Some(row.key.as_str()),
        )
    }));
    b.card(Some(t(lang, Key::SettingsDefaultAgent)));
    b.row_chips(chips);
    b.note(t(lang, Key::SettingsDefaultAgentHint));
    if let Some(note) = &defaults.agent_note {
        b.note(note);
    }
}

/// **Default permission for new chats**: the supported agents' three
/// choices, the other agents' two, and the sentence that says what they
/// mean — *Yolo* in so many words.
fn permissions(b: &mut Builder<'_>, lang: Lang, defaults: &AgentDefaults) {
    let choice = |other: bool, permission: AgentPermission, current: AgentPermission| {
        let words = match permission {
            AgentPermission::Manual => Key::SettingsPermissionManual,
            AgentPermission::Auto => Key::SettingsPermissionAuto,
            AgentPermission::Yolo => Key::SettingsPermissionYolo,
        };
        (
            Action::AgentPermission(other, permission),
            t(lang, words).to_owned(),
            permission == current,
        )
    };
    b.card(Some(t(lang, Key::SettingsDefaultPermission)));
    if defaults.permission == AgentPermission::Yolo {
        b.next_row_danger_note(t(lang, Key::SettingsPermissionYoloWarning));
    }
    b.row_choice(
        t(lang, Key::SettingsSupportedAgents),
        Some(t(lang, Key::SettingsSupportedAgentsHint)),
        AgentPermission::ALL
            .iter()
            .map(|permission| choice(false, *permission, defaults.permission))
            .collect(),
    );
    if defaults.permission_other == AgentPermission::Yolo {
        b.next_row_danger_note(t(lang, Key::SettingsPermissionYoloWarning));
    }
    b.row_choice(
        t(lang, Key::SettingsOtherAgents),
        Some(t(lang, Key::SettingsOtherAgentsHint)),
        [AgentPermission::Manual, AgentPermission::Yolo]
            .into_iter()
            .map(|permission| choice(true, permission, defaults.permission_other))
            .collect(),
    );
    b.note(t(lang, Key::SettingsDefaultPermissionHint));
}

/// The title's page-wide action.
pub(crate) fn title_button(lang: Lang) -> (&'static str, Action) {
    (
        t(lang, Key::SettingsRestoreDefaults),
        Action::RestoreAgentDefaults,
    )
}

#[cfg(test)]
mod tests;
