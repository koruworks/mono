// SPDX-License-Identifier: MPL-2.0

//! **Agent accounts in this window** (docs/features/agent-accounts): the
//! *Accounts* cards on *Settings → Coding → Agent runtimes*, what their
//! buttons do, and the sign-in tab.
//!
//! **Sign-in runs in a terminal tab** (D9), as *Install* does: the agent's
//! own `auth login` / `login`, with the account's home, where the person
//! sees the browser hand-off and its answer. **Its end is the check**: when
//! the catalog no longer has its session running, Koru asks the agent who
//! the home is signed in as (`crate::agent_accounts::check_sign_in`) and the
//! row reads what is true — signed in, or *Sign in again* (R2-Q1).

use koru_i18n::{Key, fill, t};
use koru_session_protocol::{ProcessState, SessionId, SessionProfileId, SessionSummary};
use koru_settings_ui::{AgentAccountRow, AgentAccounts};

use super::MainView;
use super::tab::TabView;
use crate::agent_accounts::{self, State, Usage, Who};

/// A sign-in tab that has not ended yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AccountSignIn {
    account: String,
    tab: u64,
    session: Option<SessionId>,
}

impl MainView {
    /// **Each agent's accounts**, for the Settings page: one card per agent
    /// accounts are offered for and that is switched on, the person's own
    /// login first.
    pub(super) fn agent_account_cards(&self) -> Vec<AgentAccounts> {
        if !agent_accounts::available() {
            return Vec::new();
        }
        let lang = crate::format::lang();
        let registry = agent_accounts::registry();
        self.agent_provider_rows()
            .into_iter()
            .filter(|row| row.on && agent_accounts::supported(&row.key))
            .map(|row| {
                let active = registry.active.get(&row.key).cloned();
                let mut rows = vec![AgentAccountRow {
                    id: None,
                    label: t(lang, Key::AgentAccountSystemDefault).to_owned(),
                    detail: detail(
                        active.is_none(),
                        &fill(t(lang, Key::AgentAccountSystemDefaultHint), &[&row.name]),
                        &(row.key.clone(), None),
                    ),
                    active: active.is_none(),
                    usable: true,
                    needs_sign_in: false,
                }];
                for account in registry.of_kind(&row.key) {
                    let is_active = active.as_deref() == Some(account.id.as_str());
                    let plan = account
                        .identity
                        .plan
                        .as_deref()
                        .map(agent_accounts::plan_label)
                        .unwrap_or_default();
                    let state = if agent_accounts::checking(&account.id) {
                        t(lang, Key::AgentAccountChecking).to_owned()
                    } else {
                        match account.state {
                            State::SigningIn => t(lang, Key::AgentAccountSigningIn).to_owned(),
                            State::NeedsSignIn => t(lang, Key::AgentAccountNeedsSignIn).to_owned(),
                            State::Removing => String::new(),
                            State::Ready => plan,
                        }
                    };
                    rows.push(AgentAccountRow {
                        id: Some(account.id.clone()),
                        label: agent_accounts::account_label(account),
                        detail: if account.state == State::Ready {
                            detail(
                                is_active,
                                &state,
                                &(row.key.clone(), Some(account.id.clone())),
                            )
                        } else {
                            state
                        },
                        active: is_active,
                        usable: account.state == State::Ready,
                        needs_sign_in: account.state == State::NeedsSignIn,
                    });
                }
                AgentAccounts {
                    key: row.key,
                    name: row.name,
                    rows,
                }
            })
            .collect()
    }

    /// Hand every Settings tab the accounts, and ask for the usage each
    /// card shows. Answers whether one moved.
    pub(super) fn sync_agent_accounts(&mut self) -> bool {
        let cards = self.agent_account_cards();
        let shown = self.panes.iter_groups().any(|(_, group)| {
            group
                .tabs()
                .iter()
                .any(|tab| matches!(tab.view, TabView::Settings(_)))
        });
        if shown {
            let registry = agent_accounts::registry();
            for card in &cards {
                agent_accounts::want_usage(&(card.key.clone(), None), false);
                for account in registry.of_kind(&card.key) {
                    if account.state == State::Ready {
                        agent_accounts::want_usage(
                            &(card.key.clone(), Some(account.id.clone())),
                            false,
                        );
                    }
                }
            }
        }
        self.each_tab_mut(|tab| match &mut tab.view {
            TabView::Settings(view) => view.set_agent_accounts(cards.clone()),
            _ => false,
        })
    }

    /// **The accounts moved** — a reading landed, a sign-in was checked, an
    /// account was added, made active or removed: the page and the pickers
    /// read again. Called on every maintenance pass; costs a comparison when
    /// nothing moved.
    pub(super) fn maintain_agent_accounts(&mut self) -> bool {
        // A Settings tab shows every account's usage: ask for what it shows,
        // at most once in five minutes per account (`want_usage`'s floor).
        if agent_accounts::available()
            && self
                .panes
                .iter_groups()
                .any(|(_, group)| matches!(group.tabs().active_tab().view, TabView::Settings(_)))
        {
            let registry = agent_accounts::registry();
            for kind in koru_agent_accounts::KINDS {
                agent_accounts::want_usage(&(kind.to_owned(), None), false);
                for account in registry.of_kind(kind) {
                    if account.state == State::Ready {
                        agent_accounts::want_usage(
                            &(kind.to_owned(), Some(account.id.clone())),
                            false,
                        );
                    }
                }
            }
        }
        let seen = Some((
            agent_accounts::generation(),
            agent_accounts::registry_stamp(),
        ));
        if seen == self.accounts_generation {
            return false;
        }
        self.accounts_generation = seen;
        if let Some(failure) = agent_accounts::take_failure() {
            tracing::warn!(target: "koru::accounts", %failure, "account operation failed");
        }
        self.sync_agent_accounts();
        self.sync_chat_accounts();
        true
    }

    /// **Each agent's accounts, for the chats' pickers**: the person's own
    /// login and each signed-in account, the active one marked, each with
    /// how much of its plan is left; and the active account's usage as the
    /// picker's report, its bar filled by what is left (Q-F).
    pub(super) fn chat_account_views(&self) -> Vec<koru_ai_ui::AgentAccountsView> {
        if !agent_accounts::available() {
            return Vec::new();
        }
        let lang = crate::format::lang();
        let registry = agent_accounts::registry();
        koru_agent_accounts::KINDS
            .iter()
            .map(|kind| {
                let kind = (*kind).to_owned();
                let active = registry.active.get(&kind).cloned();
                let mut choices = vec![koru_ai_ui::agent_catalog::config::picker::AccountChoice {
                    id: None,
                    label: t(lang, Key::AgentAccountSystemDefault).to_owned(),
                    detail: usage_detail(&(kind.clone(), None)),
                    active: active.is_none(),
                    usable: true,
                }];
                for account in registry.of_kind(&kind) {
                    if account.state == State::Removing {
                        continue;
                    }
                    let ready = account.state == State::Ready;
                    choices.push(koru_ai_ui::agent_catalog::config::picker::AccountChoice {
                        id: Some(account.id.clone()),
                        label: agent_accounts::account_label(account),
                        detail: if ready {
                            usage_detail(&(kind.clone(), Some(account.id.clone())))
                        } else if account.state == State::NeedsSignIn {
                            t(lang, Key::AgentAccountNeedsSignIn).to_owned()
                        } else {
                            t(lang, Key::AgentAccountChecking).to_owned()
                        },
                        active: active.as_deref() == Some(account.id.as_str()),
                        usable: ready,
                    });
                }
                let label = match &active {
                    None => t(lang, Key::AgentAccountSystemDefault).to_owned(),
                    Some(id) => registry
                        .account(id)
                        .map(agent_accounts::account_label)
                        .unwrap_or_default(),
                };
                let report = usage_report(&label, &(kind.clone(), active.clone()));
                koru_ai_ui::AgentAccountsView {
                    key: kind,
                    choices,
                    report,
                }
            })
            .collect()
    }

    /// Hand every chat — the pane's and every chat tab's, and chat tabs
    /// opened later — the accounts.
    pub(super) fn sync_chat_accounts(&mut self) -> bool {
        let views = self.chat_account_views();
        crate::ai_chat_view::set_agent_accounts(views.clone());
        let mut moved = self.ai_chat.set_agent_accounts(views.clone());
        moved |= self.each_tab_mut(|tab| match tab.view.chat_view_mut() {
            Some(view) => view.set_agent_accounts(views.clone()),
            None => false,
        });
        moved
    }

    /// **The chats' pickers**: an open picker asks for the usage it shows
    /// (at most once in five minutes per account), and an account chosen or
    /// *Add account…* pressed there is carried out. Answers whether anything
    /// changed.
    pub(super) fn maintain_chat_accounts(&mut self) -> bool {
        if !agent_accounts::available() {
            return false;
        }
        let mut open = self.ai_chat.model_picker_open();
        let mut requests = Vec::new();
        if let Some(request) = self.ai_chat.take_account_request() {
            requests.push(request);
        }
        self.each_tab_mut(|tab| {
            if let Some(view) = tab.view.chat_view_mut() {
                open |= view.model_picker_open();
                if let Some(request) = view.take_account_request() {
                    requests.push(request);
                }
            }
            false
        });
        if open {
            let registry = agent_accounts::registry();
            for kind in koru_agent_accounts::KINDS {
                let active = registry.active.get(kind).cloned();
                agent_accounts::want_usage(&(kind.to_owned(), active), false);
            }
        }
        let mut changed = false;
        for request in requests {
            changed |= match request {
                koru_ai_ui::AccountRequest::Use { key, account } => {
                    agent_accounts::use_account(&key, account.as_deref())
                }
                koru_ai_ui::AccountRequest::Add(key) => self.add_agent_account(&key),
            };
        }
        changed
    }

    /// *Use* on an account.
    pub(super) fn use_agent_account(&mut self, key: &str, account: Option<&str>) -> bool {
        agent_accounts::use_account(key, account)
    }

    /// *Add account*: its home, then the sign-in tab.
    pub(super) fn add_agent_account(&mut self, key: &str) -> bool {
        let Some((account, argv)) = agent_accounts::add(key) else {
            return false;
        };
        self.open_account_sign_in(account.id, key, argv);
        true
    }

    /// *Sign in again*: the sign-in tab, the account shut out of launches
    /// until it is checked.
    pub(super) fn sign_in_agent_account(&mut self, id: &str) -> bool {
        if let Some(tab) = self
            .account_signins
            .iter()
            .find(|signin| signin.account == id)
            .map(|signin| signin.tab)
            && self.bring_account_tab_forward(tab)
        {
            return true;
        }
        let Some((account, argv)) = agent_accounts::sign_in_again(id) else {
            return false;
        };
        let kind = account.kind.clone();
        self.open_account_sign_in(account.id, &kind, argv);
        true
    }

    /// *Remove*: the account and its login go.
    pub(super) fn remove_agent_account(&mut self, id: &str) -> bool {
        agent_accounts::remove(id);
        true
    }

    fn open_account_sign_in(&mut self, account: String, kind: &str, argv: Vec<String>) {
        let lang = crate::format::lang();
        let name = self
            .agent_provider_rows()
            .into_iter()
            .find(|row| row.key == kind)
            .map_or_else(|| kind.to_owned(), |row| row.name);
        let title = fill(t(lang, Key::AgentAccountSignInTab), &[&name]);
        let profile =
            koru_session_profiles::LaunchProfile::custom(SessionProfileId::mint(), title, argv);
        let tab = self.open_launch_tab(profile, None, None);
        self.account_signins
            .retain(|signin| signin.account != account);
        self.account_signins.push(AccountSignIn {
            account,
            tab,
            session: None,
        });
    }

    fn bring_account_tab_forward(&mut self, id: u64) -> bool {
        let Some((path, index)) = self.panes.iter_groups().find_map(|(path, group)| {
            group
                .tabs()
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| (path, index))
        }) else {
            return false;
        };
        self.panes.set_focus(path);
        self.select(index);
        true
    }

    /// **Has a sign-in tab ended?** Read on every session catalog, as an
    /// *Install* tab is: a sign-in whose session is no longer running — or
    /// whose tab closed before it learnt its session — is over, and the
    /// account is checked.
    pub(super) fn watch_account_signins(&mut self, sessions: &[SessionSummary]) -> bool {
        if self.account_signins.is_empty() {
            return false;
        }
        let mut signins = std::mem::take(&mut self.account_signins);
        for signin in &mut signins {
            if signin.session.is_none() {
                signin.session = self.panes.iter_groups().find_map(|(_, group)| {
                    group.tabs().iter().find_map(|tab| match &tab.view {
                        TabView::Session(view) if tab.id == signin.tab => view.session,
                        _ => None,
                    })
                });
            }
        }
        let tab_open = |view: &MainView, id: u64| {
            view.panes
                .iter_groups()
                .any(|(_, group)| group.tabs().iter().any(|tab| tab.id == id))
        };
        let mut ended = Vec::new();
        signins.retain(|signin| {
            let running = match signin.session {
                Some(session) => sessions.iter().any(|summary| {
                    summary.id == session
                        && matches!(
                            summary.process,
                            ProcessState::Starting | ProcessState::Running
                        )
                }),
                None => tab_open(self, signin.tab),
            };
            if !running {
                ended.push(signin.account.clone());
            }
            running
        });
        self.account_signins = signins;
        for account in &ended {
            agent_accounts::check_sign_in(account);
        }
        !ended.is_empty()
    }
}

/// How much of an account's plan is left, in a line, for its picker row.
fn usage_detail(who: &Who) -> String {
    let lang = crate::format::lang();
    match agent_accounts::usage(who) {
        Some(usage) => match usage.reading() {
            Some(reading) if !reading.windows.is_empty() => agent_accounts::usage_line(reading),
            _ if matches!(usage, Usage::Reading(_)) => {
                t(lang, Key::AgentAccountUsageReading).to_owned()
            }
            _ => t(lang, Key::AgentAccountUsageUnavailable).to_owned(),
        },
        None => String::new(),
    }
}

/// **The active account's usage, as the picker's report**: its label, the
/// short window's share left as the bar (filled by what is left, Q-F) and
/// when it resets, then each other window in a line.
fn usage_report(
    label: &str,
    who: &Who,
) -> Option<koru_ai_ui::agent_catalog::config::picker::report::Report> {
    let lang = crate::format::lang();
    let usage = agent_accounts::usage(who)?;
    let reading = usage.reading()?;
    let (first, rest) = reading.windows.split_first()?;
    let window_name = |kind: &agent_accounts::WindowKind| match kind {
        agent_accounts::WindowKind::Session => t(lang, Key::AgentAccountSessionWindow).to_owned(),
        agent_accounts::WindowKind::Weekly => t(lang, Key::AgentAccountWeekWindow).to_owned(),
        agent_accounts::WindowKind::WeeklyModel(model) => {
            format!("{} \u{b7} {model}", t(lang, Key::AgentAccountWeekWindow))
        }
    };
    let left = |window: &koru_agent_accounts::usage::UsageWindow| {
        fill(
            t(lang, Key::AgentAccountSessionLeft),
            &[&format!("{:.0}", window.left_percent())],
        )
    };
    let line = |window: &koru_agent_accounts::usage::UsageWindow| {
        let mut parts = vec![window_name(&window.kind), left(window)];
        if let Some(at) = window.resets_at_ms {
            parts.push(agent_accounts::resets_text(at));
        }
        parts.join(" \u{b7} ")
    };
    Some(koru_ai_ui::agent_catalog::config::picker::report::Report {
        heading: format!("{} \u{b7} {label}", t(lang, Key::AgentAccountPickerHeading)),
        counts: left(first),
        summary: line(first),
        fraction: Some(first.left_percent() / 100.0),
        details: rest.iter().map(line).collect(),
    })
}

/// A row's detail: what it is, and how much of its plan is left.
fn detail(active: bool, what: &str, who: &Who) -> String {
    let lang = crate::format::lang();
    let mut parts: Vec<String> = Vec::new();
    if active {
        parts.push(t(lang, Key::AgentAccountActive).to_owned());
    }
    if !what.is_empty() {
        parts.push(what.to_owned());
    }
    match agent_accounts::usage(who) {
        Some(usage) => match usage.reading() {
            Some(reading) if !reading.windows.is_empty() => {
                parts.push(agent_accounts::usage_line(reading));
            }
            _ if matches!(usage, Usage::Reading(_)) => {
                parts.push(t(lang, Key::AgentAccountUsageReading).to_owned());
            }
            _ => parts.push(t(lang, Key::AgentAccountUsageUnavailable).to_owned()),
        },
        None => {}
    }
    parts.join(" · ")
}
