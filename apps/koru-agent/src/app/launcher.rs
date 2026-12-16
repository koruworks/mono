// SPDX-License-Identifier: MPL-2.0

//! **The Launcher over the whole screen**: what the Agent tells it, and what
//! becomes of what is chosen in it.
//!
//! A result that exists is routed as a search result always was
//! ([`Agent::open_target`]). Something *started* is a [`LauncherIntent`]: it
//! goes to a window on the chosen workspace, or starts one, and waits its turn
//! in the router meanwhile.

use std::time::Instant;

use koru_agent_wire::{LauncherIntent, Push, SessionKind};
use koru_api_client::{RecentItem, RecentKind};
use koru_search_ui::{
    Command, Create, Disposition, LauncherAction, LauncherHost, NewDefaults, NewItem, Target,
};
use koru_session_protocol::ProfileKind;
use koru_store_core::ids::{DocumentId, ProfileId, WorkspaceId};

use uuid::Uuid;

use super::{Agent, foreground, shell_warning, spawn_shell};
use crate::capture_spool::{Captured, ChatPrompt, PromptState, Record, Spool};
use crate::chat_prompts::Prompts;
use crate::registry::ConnectionId;
use crate::route::{Intent, Started};
use crate::task_capture::{CaptureEvent, Captures};

#[cfg(test)]
mod tests;

/// A workspace, and whose it is.
pub(super) type Home = (ProfileId, WorkspaceId);

/// What was chosen, until the overlay is out of the way.
#[derive(Debug, PartialEq)]
pub(super) enum Chosen {
    /// Something that exists.
    Target(Target),
    /// A chat that exists, whole rather than at a message.
    Chat {
        chat: Uuid,
        profile: ProfileId,
    },
    Start(Home, Uuid, LauncherIntent),
    /// Koru has no profile yet: let it ask for one.
    SetUp,
}

impl Chosen {
    /// The kind, for a log line.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Target(target) => super::search_target_label(target),
            Self::Chat { .. } => "chat".into(),
            Self::Start(_, _, intent) => intent.as_str().into(),
            Self::SetUp => "set_up".into(),
        }
    }
}

/// What only a read can say, so it is read on a thread and kept between
/// openings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// The workspace `lists` are in.
    pub workspace: Option<WorkspaceId>,
    /// Its task lists: each one's id and name.
    pub lists: Vec<(String, String)>,
    /// The shell chosen in Settings, by its token.
    pub default_shell: Option<String>,
    /// Whether each of the built-in terminals can start on this computer.
    pub launchable: Vec<bool>,
}

/// What the Agent keeps for the overlay.
pub(super) struct Launching {
    /// The first words of chats, until a chat has sent them.
    pub(super) prompts: Prompts,
    /// Where tasks and chats' words are written before the overlay closes.
    spool: Spool,
    /// Tasks an earlier Agent had not delivered, until this one starts to.
    left: Vec<Record>,
    /// What delivers tasks. `None` until the Agent runs.
    captures: Option<Captures>,
    /// What [`Facts`] were last asked about, while the overlay is open.
    asked: Option<Option<WorkspaceId>>,
    facts: Facts,
    /// What the overlay was last told.
    fed: Option<NewDefaults>,
    /// The last time Recent was cleared that the windows were told of.
    cleared: Option<(ProfileId, i64)>,
}

impl Launching {
    /// Takes up what an earlier Agent left on the disk.
    pub(super) fn new(paths: &crate::Paths) -> Self {
        let spool = Spool::beside(&paths.store_dir());
        let (left, prompts) = spool
            .open()
            .into_iter()
            .partition(|record| matches!(record.what, Captured::Task(_)));
        Self {
            prompts: Prompts::new(spool.clone(), prompts, Instant::now()),
            spool,
            left,
            captures: None,
            asked: None,
            facts: Facts::default(),
            fed: None,
            cleared: None,
        }
    }
}

/// Names for what the gateway stores without one.
struct Names;

impl LauncherHost for Names {
    fn settings(&self, query: &str) -> Vec<koru_search_ui::Place> {
        let lang = koru_i18n::current();
        let sections = koru_settings_ui::Sections {
            ai: koru_features::ai(),
            reminders: koru_features::reminders(),
            ..koru_settings_ui::Sections::koru()
        };
        koru_settings_ui::find_pages(sections, koru_features::cloud_sync(), lang, query)
            .into_iter()
            .map(|page| koru_search_ui::Place {
                id: page.token().to_owned(),
                workspace: None,
                name: page.title(lang),
                detail: String::new(),
                glyph: koru_draw::icons::GEAR,
                face: None,
            })
            .collect()
    }

    fn recent_name(&self, item: &RecentItem) -> Option<String> {
        match item.kind {
            RecentKind::Settings => Some(
                koru_settings_ui::FoundPage::from_token(&item.target_id)?
                    .title(koru_i18n::current()),
            ),
            RecentKind::Shell | RecentKind::AgentTerminal => {
                koru_session_profiles::built_in_profiles()
                    .iter()
                    .find(|profile| {
                        koru_session_profiles::profile_token(&profile.id) == item.target_id
                    })
                    .map(terminal_name)
            }
            _ => None,
        }
    }
}

fn terminal_name(profile: &koru_session_profiles::LaunchProfile) -> String {
    let lang = koru_i18n::current();
    koru_session_profiles::display_name(
        profile,
        koru_i18n::t(lang, koru_i18n::Key::TerminalPlatformShell),
        koru_i18n::t(lang, koru_i18n::Key::TerminalCustomProfile),
    )
    .to_owned()
}

/// What the New tiles start, in words, by the same rule a window uses.
fn defaults(
    facts: &Facts,
    stored: &koru_settings::GlobalSettings,
    home: Option<WorkspaceId>,
) -> NewDefaults {
    let name = |kind| {
        let chosen = match kind {
            ProfileKind::Agent => &stored.default_agent_terminal,
            _ => &facts.default_shell,
        };
        let preferred: Vec<_> = chosen.as_deref().into_iter().collect();
        let profiles = koru_session_profiles::built_in_profiles();
        koru_session_profiles::TerminalChoice {
            preferred: &preferred,
            order: &stored.agent_order,
            disabled: &stored.disabled_agents,
        }
        // Until it is known, everything is taken to be there.
        .pick(kind, |index| {
            facts.launchable.get(index).copied().unwrap_or(true)
        })
        .and_then(|index| profiles.get(index).map(terminal_name))
    };
    let list = home
        .filter(|home| facts.workspace == Some(*home))
        .and_then(|home| stored.default_task_lists.get(&home.to_storage()))
        .and_then(|id| facts.lists.iter().find(|(list, _)| list == id))
        .map(|(_, name)| name.clone());
    let lang = koru_i18n::current();
    let word = |key| koru_i18n::t(lang, key).to_owned();
    NewDefaults {
        task_list: list.unwrap_or_else(|| word(koru_i18n::Key::HomeInbox)),
        shell: name(ProfileKind::Shell).unwrap_or_else(|| word(koru_i18n::Key::LchShell)),
        agent_terminal: name(ProfileKind::Agent),
    }
}

/// What an action of the overlay asks for. `home` is where new things go;
/// `window` is the workspace of the profile's window, for what opens in one.
/// `None` is something only a window offers, or an id nobody can read.
fn chosen(action: LauncherAction, home: Option<Home>, window: Option<Home>) -> Option<Chosen> {
    let place = |(profile, workspace): Home| koru_agent_wire::Place {
        profile: profile.to_storage(),
        workspace: workspace.to_storage(),
    };
    let in_window = window.or(home);
    let start = |at: Option<Home>, intent: &dyn Fn(koru_agent_wire::Place) -> LauncherIntent| {
        at.map(|at| Chosen::Start(at, Uuid::new_v4(), intent(place(at))))
    };
    let terminal = |session, profile_key: Option<String>, working_dir: Option<String>| {
        start(home, &|place| LauncherIntent::OpenSession {
            place,
            session,
            profile_key: profile_key.clone(),
            working_dir: working_dir.clone(),
        })
    };
    let chat = |prompt: Option<String>, auto_send| {
        start(home, &|place| LauncherIntent::NewChat {
            place,
            prompt: prompt.clone(),
            auto_send,
        })
    };
    let new_bot = || start(home, &|place| LauncherIntent::NewBot { place });
    match action {
        LauncherAction::New { item, words, .. } => match item {
            NewItem::Document => start(home, &|place| LauncherIntent::NewBlankDocument { place }),
            NewItem::Chat => chat(words, false),
            NewItem::Task => start(home, &|place| LauncherIntent::NewTask { place }),
            NewItem::Bot => new_bot(),
            NewItem::Shell => terminal(SessionKind::Shell, None, None),
            NewItem::AgentTerminal => terminal(SessionKind::Agent, None, None),
        },
        LauncherAction::Create {
            create: Create::Ask { text },
            ..
        } => chat(Some(text), true),
        LauncherAction::Create { .. } => None,
        LauncherAction::Command { command, .. } => match command {
            Command::NewShell => terminal(SessionKind::Shell, None, None),
            Command::NewAgentTerminal => terminal(SessionKind::Agent, None, None),
            Command::NewBot => new_bot(),
            Command::NewCanvas => start(home, &|place| LauncherIntent::NewCanvas { place }),
            Command::Socials => start(in_window, &|place| LauncherIntent::OpenSocials { place }),
            Command::Import => start(in_window, &|place| LauncherIntent::OpenImport { place }),
            Command::Welcome => start(in_window, &|place| LauncherIntent::OpenWelcome { place }),
        },
        LauncherAction::Recent { item, disposition } => recent(item, disposition, home, window),
        LauncherAction::SetUp => Some(Chosen::SetUp),
        LauncherAction::OpenTabs | LauncherAction::Destination { .. } => None,
    }
}

/// Something opened before, opened again.
fn recent(
    item: RecentItem,
    disposition: Disposition,
    home: Option<Home>,
    window: Option<Home>,
) -> Option<Chosen> {
    let profile = item.profile_id;
    let target = match item.kind {
        RecentKind::Document | RecentKind::Canvas => Target::Store {
            profile,
            workspace: item.workspace_id?,
            document: Some(DocumentId::parse(&item.target_id)?),
            node: None,
            trashed: false,
            match_text: None,
            disposition,
        },
        RecentKind::Task => Target::Task {
            profile,
            workspace: item.workspace_id?,
            document: DocumentId::parse(&item.target_id)?,
            node: item.sub_id?,
            match_text: None,
            disposition,
        },
        RecentKind::TaskList => Target::List {
            profile,
            workspace: item.workspace_id?,
            list: item.target_id,
            disposition,
        },
        RecentKind::Chat => {
            return Some(Chosen::Chat {
                chat: Uuid::parse_str(&item.target_id).ok()?,
                profile,
            });
        }
        RecentKind::Bot | RecentKind::Settings | RecentKind::Shell | RecentKind::AgentTerminal => {
            let own = item.workspace_id.map(|workspace| (profile, workspace));
            let at = match item.kind {
                RecentKind::Bot | RecentKind::Settings => own.or(window).or(home)?,
                _ => own.or(home)?,
            };
            let place = koru_agent_wire::Place {
                profile: at.0.to_storage(),
                workspace: at.1.to_storage(),
            };
            let intent = match item.kind {
                RecentKind::Bot => LauncherIntent::OpenBot {
                    place,
                    bot: item.target_id,
                    new_window: disposition == Disposition::NewWindow,
                },
                RecentKind::Settings => LauncherIntent::OpenSettings {
                    place,
                    page: item.target_id,
                },
                kind => LauncherIntent::OpenSession {
                    place,
                    session: if kind == RecentKind::Shell {
                        SessionKind::Shell
                    } else {
                        SessionKind::Agent
                    },
                    profile_key: Some(item.target_id),
                    working_dir: item.sub_id,
                },
            };
            return Some(Chosen::Start(at, Uuid::new_v4(), intent));
        }
    };
    Some(Chosen::Target(target))
}

impl Agent {
    /// A new overlay: who answers for it, and where new things go.
    pub(super) fn host_overlay(&mut self) {
        if !cfg!(test) {
            koru_i18n::set_current(koru_i18n::Lang::for_system(
                koru_window::system_locale::system_locale().as_deref(),
            ));
            let _ = self.settings.poll();
        }
        self.launching.asked = None;
        self.launching.fed = None;
        let chosen = self
            .settings
            .authoritative()
            .launcher_destination_workspace
            .as_deref()
            .and_then(WorkspaceId::parse);
        let last = self.registry.most_recent().map(|shell| shell.workspace);
        if let Some(surface) = self.overlay.as_mut() {
            surface.set_host(Box::new(Names));
            surface.set_destinations(chosen.into_iter().chain(last).collect());
            surface.host_everywhere();
        }
        self.feed_overlay();
    }

    /// Tell the overlay what its tiles start, once that or the workspace they
    /// start it in changed; and tell the windows once Recent was cleared.
    pub(super) fn feed_overlay(&mut self) -> bool {
        let Some(surface) = self.overlay.as_mut() else {
            return false;
        };
        let home = surface.destination().map(|(_, workspace)| workspace);
        if self.launching.asked != Some(home) {
            self.launching.asked = Some(home);
            if let Some(waker) = self.event_waker.clone() {
                crate::service::read_launcher_facts(self.paths.clone(), waker, home);
            }
        }
        let defaults = defaults(&self.launching.facts, self.settings.authoritative(), home);
        let changed = self.launching.fed.as_ref() != Some(&defaults);
        if changed {
            surface.set_new_defaults(Some(defaults.clone()));
            self.launching.fed = Some(defaults);
        }
        let cleared = surface.recents_cleared();
        if let Some((profile, at)) = cleared
            && cleared != self.launching.cleared
        {
            self.launching.cleared = cleared;
            self.tell_windows_recent_was_cleared(profile, at);
        }
        changed
    }

    pub(super) fn launcher_facts_read(&mut self, facts: Facts) -> bool {
        self.launching.facts = facts;
        self.feed_overlay()
    }

    /// Every window hears it and the ones on that profile act on it. One that
    /// knew already sees the same moment again and does nothing.
    fn tell_windows_recent_was_cleared(&mut self, profile: ProfileId, at: i64) {
        let windows: Vec<_> = self
            .registry
            .shells()
            .into_iter()
            .map(|shell| shell.connection)
            .collect();
        for window in windows {
            self.push(
                window,
                Push::ClearRecents {
                    profile_id: profile.to_storage(),
                    cleared_at_ms: at,
                },
            );
        }
    }

    /// Start delivering tasks: first those an earlier Agent left, whether or
    /// not a window is ever opened.
    pub(super) fn start_captures(&mut self, waker: crate::event::Waker) {
        let paths = self.paths.clone();
        let connect = std::sync::Arc::new(move || {
            crate::service::store_client(&paths, None).map_err(|error| {
                koru_store_core::errors::Error::new(
                    koru_store_core::errors::Code::StoreUnreachable,
                    error,
                )
            })
        });
        let started = Captures::start(
            self.launching.spool.clone(),
            self.paths.store_dir(),
            connect,
            std::mem::take(&mut self.launching.left),
            move |event| waker.wake(crate::event::AgentEvent::Capture(event)),
        );
        match started {
            Ok(captures) => self.launching.captures = Some(captures),
            Err(error) => tracing::error!(%error, "captured tasks cannot be delivered"),
        }
    }

    pub(super) fn capture_said(&mut self, event: CaptureEvent) -> bool {
        // Ids only: what was captured is nobody's business but its writer's.
        self.routing_log.event(format_args!("capture {event:?}"));
        false
    }

    /// What was chosen in the overlay since the last input, if anything. A new
    /// place for new things is kept here, and the overlay stays.
    pub(super) fn take_chosen(&mut self) -> Option<Chosen> {
        let surface = self.overlay.as_mut()?;
        let home = surface.destination();
        let Some(action) = surface.take_action() else {
            return match surface.take_target()? {
                Target::Place { id, .. } => {
                    let at = self.profile_window(home).or(home)?;
                    let place = koru_agent_wire::Place {
                        profile: at.0.to_storage(),
                        workspace: at.1.to_storage(),
                    };
                    let intent = LauncherIntent::OpenSettings { place, page: id };
                    Some(Chosen::Start(at, Uuid::new_v4(), intent))
                }
                target => Some(Chosen::Target(target)),
            };
        };
        if let LauncherAction::Destination { workspace, .. } = action {
            let patch = koru_settings::GlobalPatch {
                launcher_destination_workspace: koru_settings::Field::Set(workspace.to_storage()),
                ..Default::default()
            };
            self.settings
                .save(patch, |patch, stored| patch.clone().apply(stored));
            self.feed_overlay();
            return None;
        }
        let chosen = chosen(action, home, self.profile_window(home))?;
        self.kept(chosen)
    }

    /// `chosen`, once the words in it are on the disk. When the disk refuses
    /// them the overlay stays, with the words in it and the reason.
    fn kept(&mut self, chosen: Chosen) -> Option<Chosen> {
        let Chosen::Start(
            (profile, workspace),
            id,
            LauncherIntent::NewChat {
                prompt: Some(prompt),
                auto_send,
                ..
            },
        ) = &chosen
        else {
            return Some(chosen);
        };
        let mut record = Record::new(
            *profile,
            *workspace,
            Captured::ChatPrompt(ChatPrompt {
                prompt: prompt.clone(),
                auto_send: *auto_send,
                agent_key: None,
                state: PromptState::PendingDelivery,
            }),
        );
        record.id = *id;
        if let Err(error) = self.launching.prompts.send(record, Instant::now()) {
            tracing::warn!(error = %error.kind(), "a chat's words could not be kept");
            if let Some(surface) = self.overlay.as_mut() {
                let lang = koru_i18n::current();
                surface.set_host_warning(Some(
                    koru_i18n::t(lang, koru_i18n::Key::LchNotKept).to_owned(),
                ));
            }
            return None;
        }
        Some(chosen)
    }

    /// Where the profile's window is, which is where its settings and other
    /// pages open.
    fn profile_window(&self, home: Option<Home>) -> Option<Home> {
        let (profile, _) = home?;
        let shell = self.registry.route_profile(profile)?;
        Some((shell.profile, shell.workspace))
    }

    /// The overlay is gone: do what was chosen in it.
    pub(super) fn open_chosen(&mut self, chosen: Chosen) {
        match chosen {
            Chosen::Target(target) => self.open_target(target),
            Chosen::Chat { chat, profile } => self.show_workspace_chat(chat, None, Some(profile)),
            Chosen::Start(home, id, intent) => self.start_intent(home, id, intent),
            Chosen::SetUp => {
                self.restore_windows();
            }
        }
    }

    /// Hand something started in the Launcher to a window on its workspace, or
    /// start one. The router keeps it until that window says `Hello`.
    pub(super) fn start_intent(
        &mut self,
        (profile, workspace): Home,
        id: Uuid,
        intent: LauncherIntent,
    ) {
        if self.restart_gate_pending() {
            self.launching.prompts.undelivered(&id.to_string());
            self.show_restart_gate_warning();
            return;
        }
        // Koru opens hidden for what brings a window of its own.
        let background = intent.own_window();
        let intent = Intent {
            id: id.to_string(),
            intent,
        };
        let kind = intent.intent.as_str();
        let started =
            self.router
                .start(&self.registry, profile, workspace, &intent, Instant::now());
        self.routing_log.event(format_args!(
            "launcher intent kind={kind} profile={} workspace={} decision={started:?} pending={}",
            profile.to_storage(),
            workspace.to_storage(),
            self.router.pending_count()
        ));
        match started {
            Started::Deliver { connection, pid } => {
                // Before the push: receiving it is what makes the window come
                // forward.
                if let Some(pid) = pid {
                    let _ = foreground(pid);
                }
                self.deliver_intent(connection, intent);
            }
            Started::Launch => {
                let root = self.paths.explicit_root();
                match spawn_shell(profile, workspace, root, background) {
                    Ok(pid) => {
                        let _ = foreground(pid);
                    }
                    Err(error) => {
                        self.routing_log.event(format_args!(
                            "launch failed profile={} workspace={} error={error}",
                            profile.to_storage(),
                            workspace.to_storage()
                        ));
                        for lost in self.router.launch_failed(profile, workspace) {
                            self.launching.prompts.undelivered(&lost.id);
                        }
                        self.open_overlay();
                        if let Some(surface) = self.overlay.as_mut() {
                            surface.set_host_warning(Some(shell_warning(&error)));
                        }
                    }
                }
            }
            Started::AlreadyLaunching => {}
        }
    }

    fn deliver_intent(&mut self, connection: ConnectionId, intent: Intent) {
        self.push(
            connection,
            Push::LauncherIntent {
                id: intent.id,
                intent: intent.intent,
            },
        );
    }

    /// A window is on this workspace now: everything started for it, in the
    /// order it was started.
    pub(super) fn deliver_waiting_intents(
        &mut self,
        connection: ConnectionId,
        profile: ProfileId,
        workspace: WorkspaceId,
    ) {
        for intent in self
            .router
            .claim_intents(profile, workspace, Instant::now())
        {
            self.deliver_intent(connection, intent);
        }
    }
}
