// SPDX-License-Identifier: MPL-2.0

//! **The window's side of agent accounts** (docs/features/agent-accounts):
//! the registry as the Settings page and the model picker show it, the
//! operations they start, and the plan usage they show.
//!
//! Everything slow — checking who an account signed in as, removing its
//! folder, asking a service how much of a plan is left — runs on a thread
//! of its own, never the window's. Its result lands here and moves
//! [`generation`], which the window's maintenance pass reads to hand the
//! page and the pickers what changed.
//!
//! **Usage is asked for when shown**: opening the picker or the page asks
//! for the readings it shows ([`want_usage`]), at most once every five
//! minutes per account unless the person asks again (D7, §7's waits), and
//! a failed reading is simply none (usage never decides whether an agent
//! can run).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(crate) use koru_agent_accounts::usage::{NoReading, Reading, WindowKind};
pub(crate) use koru_agent_accounts::{Account, Registry, State};

/// The floor between two readings of one account's usage (§7).
const USAGE_FLOOR: Duration = Duration::from_secs(5 * 60);
/// After a failed reading, wait this long before trying again by itself.
const FAILURE_BACKOFF: Duration = Duration::from_secs(60);

/// One account of one agent: its id, `None` for System default.
pub(crate) type Who = (String, Option<String>);

/// A usage reading as the window holds it.
#[derive(Clone, Debug)]
pub(crate) enum Usage {
    /// Being asked for, with the last reading when there was one.
    Reading(Option<Reading>),
    Read(Reading),
    /// No reading: not signed in, an expired token, or the service did not
    /// answer. Logged where it happened; the person reads *Usage
    /// unavailable*.
    Failed,
}

impl Usage {
    /// The reading to show, old or new.
    pub(crate) fn reading(&self) -> Option<&Reading> {
        match self {
            Self::Reading(last) => last.as_ref(),
            Self::Read(reading) => Some(reading),
            Self::Failed => None,
        }
    }
}

#[derive(Default)]
struct Shared {
    usage: HashMap<Who, (Usage, Instant)>,
    /// Accounts whose sign-in check is running.
    checking: HashSet<String>,
    /// The last operation that failed, for the page to say.
    failure: Option<String>,
}

struct Service {
    accounts: Option<koru_agent_accounts::Accounts>,
    shared: Mutex<Shared>,
    generation: AtomicU64,
}

fn service() -> &'static Service {
    static SERVICE: OnceLock<Service> = OnceLock::new();
    SERVICE.get_or_init(|| Service {
        accounts: koru_workspace_host::cli::root_from_args()
            .or_else(koru_channel::channel_root)
            .map(|root| koru_agent_accounts::Accounts::in_root(&root)),
        shared: Mutex::new(Shared::default()),
        generation: AtomicU64::new(0),
    })
}

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    service()
        .shared
        .lock()
        .unwrap_or_else(|held| held.into_inner())
}

fn bump() {
    service().generation.fetch_add(1, Ordering::AcqRel);
}

/// Moves whenever something here changed: a reading landed, a sign-in was
/// checked, an account was removed. The window compares it on each pass.
pub(crate) fn generation() -> u64 {
    service().generation.load(Ordering::Acquire)
}

/// When the registry file last changed, or `None` while there is none: a
/// change another window or process made moves it, and the window reads
/// again. One metadata read.
pub(crate) fn registry_stamp() -> Option<std::time::SystemTime> {
    let accounts = service().accounts.as_ref()?;
    std::fs::metadata(accounts.registry_path())
        .and_then(|meta| meta.modified())
        .ok()
}

/// Whether this window can offer accounts at all (it knows its data root).
pub(crate) fn available() -> bool {
    service().accounts.is_some()
}

/// The agents accounts are offered for.
pub(crate) fn supported(kind: &str) -> bool {
    koru_agent_accounts::supported(kind)
}

/// The registry as it is now. A small local file, read when a page or a
/// picker is built.
pub(crate) fn registry() -> Registry {
    service()
        .accounts
        .as_ref()
        .map(koru_agent_accounts::Accounts::read)
        .unwrap_or_default()
}

/// The home a reading of `who` is asked about.
fn home_of(who: &Who) -> Option<PathBuf> {
    let (kind, id) = who;
    match id {
        None => koru_agent_accounts::default_home(kind),
        Some(id) => Some(service().accounts.as_ref()?.home(kind, id)),
    }
}

/// The usage of `who` as held now, if any was asked for.
pub(crate) fn usage(who: &Who) -> Option<Usage> {
    shared().usage.get(who).map(|(usage, _)| usage.clone())
}

/// **Ask for `who`'s usage**, unless it was read in the last five minutes
/// (or failed in the last minute) and `again` is not set. Returns at once;
/// the reading lands on a thread of its own.
pub(crate) fn want_usage(who: &Who, again: bool) {
    let now = Instant::now();
    {
        let mut shared = shared();
        let last = shared.usage.get(who).cloned();
        let fresh = match &last {
            Some((Usage::Reading(_), _)) => true,
            Some((Usage::Read(_), at)) => !again && now.duration_since(*at) < USAGE_FLOOR,
            Some((Usage::Failed, at)) => !again && now.duration_since(*at) < FAILURE_BACKOFF,
            None => false,
        };
        if fresh {
            return;
        }
        let previous = last.and_then(|(usage, _)| usage.reading().cloned());
        shared
            .usage
            .insert(who.clone(), (Usage::Reading(previous), now));
    }
    let who = who.clone();
    let _ = std::thread::Builder::new()
        .name("koru-account-usage".into())
        .spawn(move || {
            let result = match home_of(&who) {
                Some(home) => koru_agent_accounts::usage::read(&who.0, &home),
                None => Err(NoReading::NotSignedIn),
            };
            let usage = match result {
                Ok(reading) => Usage::Read(reading),
                Err(why) => {
                    tracing::info!(target: "koru::accounts", kind = %who.0, %why, "no usage reading");
                    Usage::Failed
                }
            };
            shared().usage.insert(who, (usage, Instant::now()));
            bump();
        });
}

/// **Add an account**: its folder and home, then the sign-in tab's command
/// with the home's environment, for the window to open. The account is
/// not used until its sign-in is checked ([`check_sign_in`]).
pub(crate) fn add(kind: &str) -> Option<(Account, Vec<String>)> {
    let accounts = service().accounts.as_ref()?;
    match accounts.add(kind) {
        Ok(account) => {
            let argv = sign_in_script(kind, &accounts.home(kind, &account.id))?;
            bump();
            Some((account, argv))
        }
        Err(error) => {
            tracing::warn!(target: "koru::accounts", %error, kind, "account not added");
            shared().failure = Some(error.to_string());
            bump();
            None
        }
    }
}

/// **Sign an account in again**: marked as signing in, and the sign-in
/// tab's command for the window to open.
pub(crate) fn sign_in_again(id: &str) -> Option<(Account, Vec<String>)> {
    let accounts = service().accounts.as_ref()?;
    let account = accounts.begin_sign_in(id).ok().flatten()?;
    let argv = sign_in_script(&account.kind, &accounts.home(&account.kind, id))?;
    bump();
    Some((account, argv))
}

/// **A sign-in tab has ended**, however it ended: ask the agent who the
/// home is signed in as, on a thread of its own, and record it (R2-Q1).
pub(crate) fn check_sign_in(id: &str) {
    let Some(accounts) = service().accounts.clone() else {
        return;
    };
    if !shared().checking.insert(id.to_owned()) {
        return;
    }
    let id = id.to_owned();
    let _ = std::thread::Builder::new()
        .name("koru-account-check".into())
        .spawn(move || {
            match accounts.finish_sign_in(&id) {
                Ok(Some(account)) => {
                    tracing::info!(target: "koru::accounts", kind = %account.kind, state = ?account.state, "account sign-in checked");
                    let who = (account.kind.clone(), Some(account.id.clone()));
                    shared().usage.remove(&who);
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(target: "koru::accounts", %error, "account sign-in not checked");
                }
            }
            shared().checking.remove(&id);
            bump();
        });
}

/// Whether `id`'s sign-in is being checked.
pub(crate) fn checking(id: &str) -> bool {
    shared().checking.contains(id)
}

/// **Make an account active** (`None`: System default). New chats, the
/// next message of an open chat, a Bot's next run and a new terminal tab
/// use it. Returns whether it changed.
pub(crate) fn use_account(kind: &str, id: Option<&str>) -> bool {
    let Some(accounts) = service().accounts.as_ref() else {
        return false;
    };
    match accounts.set_active(kind, id) {
        Ok(changed) => {
            if changed {
                tracing::info!(target: "koru::accounts", kind, system_default = id.is_none(), "account selected");
                bump();
            }
            changed
        }
        Err(error) => {
            tracing::warn!(target: "koru::accounts", %error, kind, "account not selected");
            shared().failure = Some(error.to_string());
            bump();
            false
        }
    }
}

/// **Remove an account**, on a thread of its own: its folder, and with it
/// its login, is deleted.
pub(crate) fn remove(id: &str) {
    let Some(accounts) = service().accounts.clone() else {
        return;
    };
    let id = id.to_owned();
    let _ = std::thread::Builder::new()
        .name("koru-account-remove".into())
        .spawn(move || {
            if let Err(error) = accounts.remove(&id) {
                tracing::warn!(target: "koru::accounts", %error, "account not removed");
                shared().failure = Some(error.to_string());
            }
            bump();
        });
}

/// **The sign-in tab's command**: the agent's own sign-in, run with the
/// account's home, in a shell that waits for Enter before the tab closes.
fn sign_in_script(kind: &str, home: &std::path::Path) -> Option<Vec<String>> {
    let argv = koru_agent_accounts::sign_in_argv(kind)?;
    let command: Vec<String> = argv
        .iter()
        .map(|part| part.to_string_lossy().into_owned())
        .collect();
    let env = koru_agent_accounts::env_for(kind, "", home);
    let lang = crate::format::lang();
    let close = koru_i18n::t(lang, koru_i18n::Key::AgentAccountSignInClose).to_owned();
    if cfg!(windows) {
        let mut statements = Vec::new();
        for name in &env.unset {
            statements.push(format!(
                "Remove-Item Env:{} -ErrorAction SilentlyContinue",
                name.to_string_lossy()
            ));
        }
        for (name, value) in &env.set {
            statements.push(format!(
                "$env:{} = {}",
                name.to_string_lossy(),
                ps_quote(&value.to_string_lossy())
            ));
        }
        statements.push(format!("& {}", command.join(" ")));
        statements.push("Write-Host ''".to_owned());
        statements.push(format!("$null = Read-Host {}", ps_quote(&close)));
        Some(vec![
            "powershell.exe".to_owned(),
            "-NoLogo".to_owned(),
            "-NoProfile".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-Command".to_owned(),
            statements.join("; "),
        ])
    } else {
        let mut lines = Vec::new();
        for name in &env.unset {
            lines.push(format!("unset {}", name.to_string_lossy()));
        }
        for (name, value) in &env.set {
            lines.push(format!(
                "export {}={}",
                name.to_string_lossy(),
                sh_quote(&value.to_string_lossy())
            ));
        }
        lines.push(command.join(" "));
        lines.push(format!("printf '\\n%s ' {}", sh_quote(&close)));
        lines.push("read -r koru_reply".to_owned());
        Some(vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            lines.join("\n"),
        ])
    }
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn ps_quote(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('\'');
    for c in text.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    quoted.push('\'');
    quoted
}

/// What a person reads for an account: its email, else its plan, else that
/// it is still signing in.
pub(crate) fn account_label(account: &Account) -> String {
    let lang = crate::format::lang();
    account
        .identity
        .label()
        .unwrap_or_else(|| koru_i18n::t(lang, koru_i18n::Key::AgentAccountUnnamed).to_owned())
}

/// The plan, capitalised as a person writes it: *Max*, *Pro*, *Plus*.
pub(crate) fn plan_label(plan: &str) -> String {
    let mut chars = plan.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// **A reading in one line**: each window's share left, the short window
/// first — *66% left · week 88% left*.
pub(crate) fn usage_line(reading: &Reading) -> String {
    let lang = crate::format::lang();
    reading
        .windows
        .iter()
        .map(|window| {
            let left = format!("{:.0}", window.left_percent());
            let key = match &window.kind {
                WindowKind::Session => koru_i18n::Key::AgentAccountSessionLeft,
                WindowKind::Weekly => koru_i18n::Key::AgentAccountWeekLeft,
                WindowKind::WeeklyModel(_) => koru_i18n::Key::AgentAccountWeekModelLeft,
            };
            match &window.kind {
                WindowKind::WeeklyModel(model) => {
                    koru_i18n::fill(koru_i18n::t(lang, key), &[model, &left])
                }
                _ => koru_i18n::fill(koru_i18n::t(lang, key), &[&left]),
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// When a window resets, as a person reads it: *resets 4:10 PM*, or the
/// weekday for one more than a day away.
pub(crate) fn resets_text(at_ms: i64) -> String {
    let lang = crate::format::lang();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let when = koru_i18n::time::relative_narrow(lang, now, at_ms);
    koru_i18n::fill(
        koru_i18n::t(lang, koru_i18n::Key::AgentAccountResetsIn),
        &[&when],
    )
}

/// The last operation that failed, taken once.
pub(crate) fn take_failure() -> Option<String> {
    shared().failure.take()
}
