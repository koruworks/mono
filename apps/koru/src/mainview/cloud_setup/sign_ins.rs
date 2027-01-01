// SPDX-License-Identifier: MPL-2.0
//! The sign-ins a Pod keeps for its Bots' agents.
//!
//! A Pod holds one sign-in for each agent. The first Bot of an agent signs
//! in on the Pod, and every later Bot of that agent uses that sign-in unless
//! it has one of its own. Three things a person does with that are here:
//!
//! - **Before a Bot moves to a Pod**, they are shown the sign-in it would
//!   start using and what that exposes, and say yes once. The Pod's own
//!   list is the record: a Bot it already lists is not asked about again.
//! - **Disconnect one Bot** from its sign-in. The Pod's other Bots keep it.
//! - **Sign a shared account out** for every Bot that shares it. The list
//!   is read first, the request repeats the generation the list showed, and
//!   a Pod that says the account changed since is read again and the
//!   question asked again.
//!
//! Every request goes through the signed-in Agent and is answered later, on
//! the three hooks at the end of this file. Nothing here waits. The only
//! thing ever shown of an account is the alias the Pod gave it.
use super::MainView;
use crate::mainview::{ToastPayload, trash::ConfirmSubject};
use koru_agent_wire::{AccountCommand, AccountOperationResult, PodProviderAccount};
use koru_ai_core::bots::BotId;
use koru_i18n::{Key, fill, t};
use koru_workspace_host::{
    PaneRequest,
    account_ui::{CommandAdmission, CommandFailure, CommandSubmissionId},
};
use std::time::Instant;
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// A confirmed move, held while the Pod is asked about its sign-ins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::mainview) struct Move {
    pub tab: u64,
    pub bot: BotId,
    pub profile: Uuid,
    pub selection: String,
    pub destination: Uuid,
}

/// One shared account as the list showed it.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::mainview) struct Shared {
    account_id: String,
    agent: String,
    alias: String,
    /// What the revoke must repeat, so it cannot remove an account that
    /// changed after the person read the list.
    generation: u64,
    /// The Bots that would be signed out.
    bots: usize,
}

// The alias is the Pod's own label, never an address. It is still left out
// of anything that could reach a log.
impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("agent", &self.agent)
            .field("generation", &self.generation)
            .field("bots", &self.bots)
            .finish_non_exhaustive()
    }
}

/// One request the Agent has not answered yet.
pub(super) struct Pending {
    submission: CommandSubmissionId,
    owner_scope: u64,
    generation: Option<u64>,
    asked: Asked,
}

enum Asked {
    /// The Pod's sign-ins, before a Bot moves there.
    BeforeMove(Move),
    /// The Pod's sign-ins, to offer the shared ones. `changed`: the Pod
    /// said an account changed while the person was looking.
    Shared {
        pod_id: String,
        changed: bool,
    },
    Disconnect {
        pod_id: String,
        bot: BotId,
    },
    /// `rest` are the accounts still to sign out after this one, and
    /// `signed_out` the Bots signed out so far.
    Revoke {
        pod_id: String,
        account_id: String,
        rest: Vec<Shared>,
        signed_out: usize,
    },
}

/// The sign-in a Bot would start using on a Pod: the one the Pod keeps for
/// its agent, unless the Pod already lists the Bot under an account for
/// that agent. A Bot it lists was asked about before, or has a sign-in of
/// its own, and neither is asked about again.
///
/// The Pod keeps the account its Bots share. While none is shared it keeps
/// the account one Bot uses, which is how the first Bot's sign-in becomes
/// the Pod's. Of several it is the first by its id, and an account no Bot
/// uses is not on the Pod any more. The Pod picks by this same rule when
/// the Bot arrives, so the account named here is the one the Bot is given.
pub(super) fn would_use<'a>(
    providers: &'a [PodProviderAccount],
    agent: &str,
    bot: Uuid,
) -> Option<&'a PodProviderAccount> {
    let of_agent = || {
        providers
            .iter()
            .filter(|account| account.provider == agent && !account.bots.is_empty())
    };
    let listed = |account: &PodProviderAccount| {
        account
            .bots
            .iter()
            .any(|bound| Uuid::parse_str(&bound.bot_id).ok() == Some(bot))
    };
    if of_agent().any(listed) {
        return None;
    }
    let first = |shared: bool| {
        of_agent()
            .filter(|account| account.shared == shared)
            .min_by(|a, b| a.account_id.cmp(&b.account_id))
    };
    first(true).or_else(|| first(false))
}

/// The accounts the Bots of a Pod share, as the dialog lists them. A Bot
/// with a sign-in of its own is not counted: it keeps it.
pub(super) fn shared(providers: &[PodProviderAccount]) -> Vec<Shared> {
    providers
        .iter()
        .filter(|account| account.shared)
        .map(|account| Shared {
            account_id: account.account_id.clone(),
            agent: account.provider.clone(),
            alias: account.account_alias.clone(),
            generation: account.binding_generation,
            bots: account
                .bots
                .iter()
                .filter(|bound| !bound.is_override)
                .count(),
        })
        .collect()
}

/// What the Pod answered to signing a shared account out.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Revoked {
    /// Done, for this many Bots.
    Done(usize),
    /// The account changed since the list was read. Nothing was removed:
    /// the list is read again and the person asked again.
    Changed,
    /// Anything else, a busy service included: nothing is known to have
    /// changed, and it is worth trying again later.
    Failed,
}

pub(super) fn revoked(result: &AccountOperationResult, pod: &str, account: &str) -> Revoked {
    match result {
        AccountOperationResult::SharedPodProviderRevoked {
            pod_id,
            provider_account_id,
            affected_bots,
            ..
        } if pod_id == pod && provider_account_id == account => Revoked::Done(affected_bots.len()),
        AccountOperationResult::Failed { code } if code == "binding_changed" => Revoked::Changed,
        _ => Revoked::Failed,
    }
}

/// An agent as people know it.
fn agent_name(agent: &str) -> &str {
    match agent {
        "grok" => "Grok",
        "claude" => "Claude",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "muse" => "Muse",
        "kimi" => "Kimi",
        "devin" => "Devin",
        other => other,
    }
}

/// One row of the shared accounts: the agent, the Pod's alias for the
/// account and how many Bots share it.
pub(super) fn row(lang: koru_i18n::Lang, account: &Shared) -> String {
    fill(
        t(lang, Key::CloudSignInRevokeRow),
        &[
            agent_name(&account.agent),
            &account.alias,
            &account.bots.to_string(),
        ],
    )
}

/// The question that signs shared accounts out. One account is named in
/// the question; several are ticked in a list, and none is ticked for the
/// person.
pub(super) fn revoke_question(
    lang: koru_i18n::Lang,
    pod_name: &str,
    accounts: &[Shared],
    changed: bool,
) -> koru_ui::Confirm {
    let mut body = String::new();
    if changed {
        body.push_str(t(lang, Key::CloudSignInRevokeChanged));
        body.push_str("\n\n");
    }
    if let [only] = accounts {
        body.push_str(&row(lang, only));
        body.push_str("\n\n");
    }
    body.push_str(t(lang, Key::CloudSignInRevokeBody));
    let dialog = koru_ui::Confirm::localized(
        fill(t(lang, Key::CloudSignInRevokeTitle), &[pod_name]),
        body,
        t(lang, Key::CloudSignInRevokeAction),
        t(lang, Key::BotsDialogCancel),
    );
    if accounts.len() > 1 {
        dialog.with_options(
            t(lang, Key::CloudSignInShared),
            t(lang, Key::ReminderFilterAll),
            t(lang, Key::UiLabOptionNone),
            accounts.iter().map(|account| row(lang, account)).collect(),
        )
    } else {
        dialog
    }
}

/// The question before a Bot starts using a sign-in already on a Pod:
/// which one, by its alias, and what that exposes.
pub(super) fn use_question(
    lang: koru_i18n::Lang,
    pod_name: &str,
    bot_name: &str,
    agent: &str,
    alias: &str,
) -> koru_ui::Confirm {
    koru_ui::Confirm::asking(
        fill(t(lang, Key::CloudSignInUseTitle), &[pod_name]),
        fill(
            t(lang, Key::CloudSignInUseBody),
            &[bot_name, agent_name(agent), alias],
        ),
        t(lang, Key::CloudSignInUseAction),
        t(lang, Key::BotsDialogCancel),
    )
}

/// The question before one Bot stops using its sign-in.
pub(super) fn disconnect_question(
    lang: koru_i18n::Lang,
    bot_name: &str,
    pod_name: &str,
) -> koru_ui::Confirm {
    koru_ui::Confirm::localized(
        fill(t(lang, Key::CloudSignInDisconnectTitle), &[bot_name]),
        fill(
            t(lang, Key::CloudSignInDisconnectBody),
            &[bot_name, pod_name],
        ),
        t(lang, Key::CloudSignInDisconnect),
        t(lang, Key::BotsDialogCancel),
    )
}

/// The accounts a yes to [`revoke_question`] signs out: the one it named,
/// or the ones ticked.
pub(in crate::mainview) fn chosen(dialog: &koru_ui::Confirm, accounts: &[Shared]) -> Vec<Shared> {
    if accounts.len() == 1 {
        return accounts.to_vec();
    }
    dialog
        .selected_options()
        .filter_map(|index| accounts.get(index).cloned())
        .collect()
}

impl MainView {
    /// By the Move picker's own list when it has one for this Pod, which
    /// can be newer than the watcher's, and by the watcher's otherwise.
    fn pod_keeps_sign_ins(&self, pod: &str) -> bool {
        Uuid::parse_str(pod).is_ok_and(|id| self.cloud_watch.sign_in_pods.contains_key(&id))
            || self.current_cloud_pods().iter().any(|listed| {
                listed.id == pod && crate::bots::cloud_pods::state::keeps_sign_ins(listed)
            })
    }

    fn pod_label(&self, pod: &str) -> String {
        self.current_cloud_pods()
            .iter()
            .find(|listed| listed.id == pod)
            .map(|listed| listed.name.clone())
            .or_else(|| {
                let id = Uuid::parse_str(pod).ok()?;
                self.cloud_watch.sign_in_pods.get(&id).cloned()
            })
            .unwrap_or_default()
    }

    fn pod_of(&self, bot: BotId) -> Option<String> {
        let id = bot.as_uuid().to_string();
        self.current_cloud_pods()
            .iter()
            .find(|pod| pod.bots.contains(&id))
            .map(|pod| pod.id.clone())
    }

    fn agent_of(&self, bot: BotId) -> Option<String> {
        let row = self.explore.bots().row(bot)?;
        super::runtime(row.provider.as_str()).map(str::to_owned)
    }

    fn sign_in_toast(&mut self, message: String) -> bool {
        self.toast = Some((
            koru_ui::Toast::new(message, None, Instant::now()),
            ToastPayload::None,
        ));
        true
    }

    fn ask_agent(&mut self, asked: Asked, command: impl FnOnce(String) -> AccountCommand) -> bool {
        let Some((owner_scope, account)) = self.move_account() else {
            return false;
        };
        let submission = CommandSubmissionId::next();
        self.cloud_watch.sign_ins.push(Pending {
            submission,
            owner_scope,
            generation: None,
            asked,
        });
        self.ask_pane(PaneRequest::AccountTracked {
            submission,
            owner_scope,
            command: command(account),
        });
        true
    }

    /// Whether a move is waiting on a Pod's answer about its sign-ins.
    pub(super) fn sign_in_pending(&self) -> bool {
        !self.cloud_watch.sign_ins.is_empty()
    }

    /// A confirmed move to a Pod. A Pod that keeps sign-ins is asked which
    /// one this Bot would use before anything else happens; any other Pod
    /// goes on as before. `None` hands the move back to be continued now.
    pub(super) fn ask_move_sign_in(&mut self, wanted: Move) -> Option<bool> {
        let pod = wanted.destination.to_string();
        if !self.pod_keeps_sign_ins(&pod) {
            return None;
        }
        let asked = self.ask_agent(Asked::BeforeMove(wanted), |account| {
            AccountCommand::ListPodProviders {
                account,
                pod_id: pod,
            }
        });
        Some(
            asked
                || self.open_cloud_setup(Err(t(crate::format::lang(), Key::CloudSignInListFailed))),
        )
    }

    /// The yes to "use the sign-in on this Pod": the move goes on.
    pub(in crate::mainview) fn use_pod_sign_in(&mut self, wanted: Move) -> bool {
        self.recheck_move(
            wanted.tab,
            wanted.bot,
            wanted.profile,
            wanted.selection,
            false,
            Some(wanted.destination),
        )
    }

    /// Ask before one Bot stops using its agent's sign-in on its Pod.
    pub(in crate::mainview) fn ask_bot_sign_in_disconnect(&mut self, bot: BotId) -> bool {
        let lang = crate::format::lang();
        let (Some(pod_id), Some(row)) = (self.pod_of(bot), self.explore.bots().row(bot)) else {
            return false;
        };
        if !self.pod_keeps_sign_ins(&pod_id) || self.agent_of(bot).is_none() {
            return false;
        }
        let name = row.name.clone();
        let pod_name = self.pod_label(&pod_id);
        self.confirm = Some((
            disconnect_question(lang, &name, &pod_name),
            ConfirmSubject::DisconnectBotSignIn { pod_id, bot },
        ));
        true
    }

    /// The yes: only this Bot is disconnected.
    pub(in crate::mainview) fn disconnect_bot_sign_in(
        &mut self,
        pod_id: String,
        bot: BotId,
    ) -> bool {
        let Some(provider) = self.agent_of(bot) else {
            return false;
        };
        let asked = Asked::Disconnect {
            pod_id: pod_id.clone(),
            bot,
        };
        self.ask_agent(asked, |account| AccountCommand::DisconnectBotProvider {
            account,
            pod_id,
            bot_id: bot.as_uuid().to_string(),
            provider,
        }) || self.sign_in_toast(t(crate::format::lang(), Key::CloudSignInChangeFailed).to_owned())
    }

    /// Read a Pod's sign-ins to offer the shared ones.
    pub(in crate::mainview) fn ask_shared_sign_ins(&mut self, pod_id: String) -> bool {
        self.list_shared_sign_ins(pod_id, false)
    }

    fn list_shared_sign_ins(&mut self, pod_id: String, changed: bool) -> bool {
        if !self.pod_keeps_sign_ins(&pod_id) {
            return false;
        }
        let asked = Asked::Shared {
            pod_id: pod_id.clone(),
            changed,
        };
        self.ask_agent(asked, |account| AccountCommand::ListPodProviders {
            account,
            pod_id,
        }) || self.sign_in_toast(t(crate::format::lang(), Key::CloudSignInListFailed).to_owned())
    }

    /// The yes: sign the chosen accounts out, one request at a time.
    pub(in crate::mainview) fn revoke_shared_sign_ins(
        &mut self,
        pod_id: String,
        accounts: Vec<Shared>,
    ) -> bool {
        self.revoke_next(pod_id, accounts, 0)
    }

    fn revoke_next(
        &mut self,
        pod_id: String,
        mut accounts: Vec<Shared>,
        signed_out: usize,
    ) -> bool {
        if accounts.is_empty() {
            return self.sign_in_toast(fill(
                t(crate::format::lang(), Key::CloudSignInRevokedToast),
                &[&signed_out.to_string()],
            ));
        }
        let next = accounts.remove(0);
        let asked = Asked::Revoke {
            pod_id: pod_id.clone(),
            account_id: next.account_id.clone(),
            rest: accounts,
            signed_out,
        };
        self.ask_agent(asked, |account| AccountCommand::RevokeSharedPodProvider {
            account,
            pod_id,
            provider_account_id: next.account_id,
            expected_generation: next.generation,
        }) || self.sign_in_toast(t(crate::format::lang(), Key::CloudSignInChangeFailed).to_owned())
    }

    pub(in crate::mainview) fn sign_in_command_admitted(
        &mut self,
        admission: CommandAdmission,
    ) -> bool {
        let Some(pending) = self
            .cloud_watch
            .sign_ins
            .iter_mut()
            .find(|pending| pending.submission == admission.submission)
        else {
            return false;
        };
        pending.generation = Some(admission.generation);
        true
    }

    /// The Agent could not take the request at all.
    pub(in crate::mainview) fn sign_in_command_failed(&mut self, failure: CommandFailure) -> bool {
        let Some(index) = self
            .cloud_watch
            .sign_ins
            .iter()
            .position(|pending| pending.submission == failure.submission)
        else {
            return false;
        };
        let pending = self.cloud_watch.sign_ins.swap_remove(index);
        // A revoke that may have reached the Pod is not known to have
        // failed. The list is read again so the person sees what is there.
        if failure.uncertain
            && let Asked::Revoke { pod_id, .. } = pending.asked
        {
            return self.list_shared_sign_ins(pod_id, false);
        }
        self.sign_in_answered(
            pending.asked,
            &AccountOperationResult::Failed {
                code: "bot_session_unavailable".into(),
            },
        )
    }

    pub(in crate::mainview) fn sign_in_result(
        &mut self,
        owner_scope: u64,
        generation: u64,
        result: &AccountOperationResult,
    ) -> bool {
        let Some(index) = self.cloud_watch.sign_ins.iter().position(|pending| {
            pending.owner_scope == owner_scope && pending.generation == Some(generation)
        }) else {
            return false;
        };
        let pending = self.cloud_watch.sign_ins.swap_remove(index);
        self.sign_in_answered(pending.asked, result)
    }

    fn sign_in_answered(&mut self, asked: Asked, result: &AccountOperationResult) -> bool {
        let lang = crate::format::lang();
        // An answer for another account's question is no answer.
        let listed = |pod: &str| match result {
            AccountOperationResult::PodProviders { pod_id, providers } if pod_id == pod => {
                Some(providers.as_slice())
            }
            _ => None,
        };
        match asked {
            Asked::BeforeMove(wanted) => {
                let pod = wanted.destination.to_string();
                // Not read, for any reason: the person was not shown what
                // the Bot would use, so the Bot does not move.
                let Some(providers) = listed(&pod) else {
                    return self.open_cloud_setup(Err(t(lang, Key::CloudSignInListFailed)));
                };
                let found = self.agent_of(wanted.bot).and_then(|agent| {
                    would_use(providers, &agent, wanted.bot.as_uuid())
                        .map(|account| (agent, account.account_alias.clone()))
                });
                let Some((agent, alias)) = found else {
                    return self.use_pod_sign_in(wanted);
                };
                let bot_name = self
                    .explore
                    .bots()
                    .row(wanted.bot)
                    .map_or_else(String::new, |row| row.name.clone());
                self.confirm = Some((
                    use_question(lang, &self.pod_label(&pod), &bot_name, &agent, &alias),
                    ConfirmSubject::UsePodSignIn(wanted),
                ));
                true
            }
            Asked::Shared { pod_id, changed } => {
                let Some(providers) = listed(&pod_id) else {
                    return self.sign_in_toast(t(lang, Key::CloudSignInListFailed).to_owned());
                };
                let accounts = shared(providers);
                let pod_name = self.pod_label(&pod_id);
                if accounts.is_empty() {
                    return self
                        .sign_in_toast(fill(t(lang, Key::CloudSignInSharedNone), &[&pod_name]));
                }
                self.confirm = Some((
                    revoke_question(lang, &pod_name, &accounts, changed),
                    ConfirmSubject::RevokeSharedSignIns { pod_id, accounts },
                ));
                true
            }
            Asked::Disconnect { pod_id, bot } => {
                let done = matches!(result, AccountOperationResult::BotProviderDisconnected {
                    pod_id: answered,
                    bot_id,
                    ..
                } if *answered == pod_id && Uuid::parse_str(bot_id).ok() == Some(bot.as_uuid()));
                let name = self
                    .explore
                    .bots()
                    .row(bot)
                    .map_or_else(String::new, |row| row.name.clone());
                self.sign_in_toast(if done {
                    fill(t(lang, Key::CloudSignInDisconnectedToast), &[&name])
                } else {
                    t(lang, Key::CloudSignInChangeFailed).to_owned()
                })
            }
            Asked::Revoke {
                pod_id,
                account_id,
                rest,
                signed_out,
            } => match revoked(result, &pod_id, &account_id) {
                Revoked::Done(bots) => self.revoke_next(pod_id, rest, signed_out + bots),
                // Read again, with a read, and ask again: what the person
                // agreed to sign out is not what is there now.
                Revoked::Changed => self.list_shared_sign_ins(pod_id, true),
                Revoked::Failed => {
                    self.sign_in_toast(t(lang, Key::CloudSignInChangeFailed).to_owned())
                }
            },
        }
    }
}
