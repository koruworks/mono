// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::bots::link;
use koru_api_client::{Client, QUEUE_CAPABILITY, bot_routines};

pub(super) fn start() -> Option<mpsc::Sender<Command>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("bots-hub".into())
        .spawn(move || {
            run(rx, Gateway::default());
        })
        .ok()?;
    Some(tx)
}

pub(super) fn run(rx: mpsc::Receiver<Command>, mut reader: impl Reader) {
    let mut hub = BotsHub::default();
    let mut next = Instant::now();
    loop {
        let first = if hub.visits.is_empty() {
            match rx.recv() {
                Ok(command) => Some(command),
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        };
        let mut due = first.is_none();
        for command in first.into_iter().chain(rx.try_iter()) {
            due |= hub.command(command);
        }
        if due || Instant::now() >= next {
            hub.tick(&mut reader);
            next = Instant::now() + Duration::from_secs(1);
        }
    }
}

#[derive(Default)]
struct Gateway {
    client: Option<Client>,
}

fn refused(code: &str) -> Problem {
    match code {
        "forbidden"
        | "unauthenticated"
        | "wrong_owner"
        | "not_allowed"
        | "access_denied"
        | "workspace_not_found"
        | "profile_not_found" => Problem::Denied,
        _ => Problem::Offline,
    }
}

impl From<link::Failure> for Problem {
    fn from(error: link::Failure) -> Self {
        match error {
            error if error.update_required() => Self::Update,
            link::Failure::Unanswered => Self::Offline,
            link::Failure::Refused(code) => refused(&code),
        }
    }
}

impl From<koru_store_core::Error> for Problem {
    fn from(error: koru_store_core::Error) -> Self {
        use koru_store_core::Code;
        match error.code {
            Code::SchemaTooNew => Self::Update,
            Code::Forbidden
            | Code::Unauthenticated
            | Code::WorkspaceNotFound
            | Code::ProfileNotFound => Self::Denied,
            _ => Self::Offline,
        }
    }
}

impl Gateway {
    fn with<T>(&mut self, read: impl FnOnce(&Client) -> Result<T, Problem>) -> Result<T, Problem> {
        let client = match self.client.take() {
            Some(client) => client,
            None => link::connect_checked(crate::search::gateway_root().as_deref())?,
        };
        let result = read(&client)?;
        self.client = Some(client);
        Ok(result)
    }
}

impl Clock {
    pub(super) fn decode(
        boot: Option<&str>,
        revision: Option<u64>,
        capabilities: &[String],
    ) -> Result<Self, Problem> {
        let stamp = boot
            .and_then(|id| Uuid::parse_str(id).ok())
            .zip(revision)
            .map(|(engine_boot, assign_summary_rev)| Stamp {
                membership: None,
                engine_boot,
                assign_summary_rev,
            });
        let supports_queue = capabilities.iter().any(|name| name == QUEUE_CAPABILITY);
        if supports_queue && stamp.is_none() {
            // Never install an unstamped page from a service claiming paging support.
            return Err(Problem::Offline);
        }
        // Older services may omit both fields. The roster still makes its
        // ordinary read, which distinguishes old service from a lost worker.
        Ok(Self {
            stamp,
            supports_queue,
        })
    }
}

impl Reader for Gateway {
    fn signal(&mut self) -> Result<Clock, Problem> {
        self.with(|client| {
            let status = client.assignment_gateway_status()?;
            Clock::decode(
                status.engine_boot.as_deref(),
                status.assign_summary_rev,
                &status.capabilities,
            )
        })
    }

    fn summary(&mut self, scope: Scope, clock: Clock) -> Result<Snapshot, Problem> {
        self.with(|client| {
            let workspace = scope.workspace;
            let bots = link::roster(client, workspace)?;
            let creations = link::creations(client, workspace)?;
            let activity = link::activities(client, workspace)?;
            let waiting = if clock.supports_queue {
                let request = queue::Waiting {
                    include_global: false,
                    workspace,
                    filter: None,
                    cursor: None,
                };
                let bot_routines::Response::Waiting { page } = client
                    .ai()
                    .bot_routine(&bot_routines::Command::Waiting(request))
                    .map_err(|e| Problem::from(link::Failure::Refused(e.code)))?
                else {
                    return Err(Problem::Offline);
                };
                Some(page)
            } else {
                None
            };
            Ok(Snapshot {
                bots,
                activity,
                creations,
                waiting,
            })
        })
    }

    fn marks(&mut self, ask: queue::Marks) -> Result<queue::MarksPage, Problem> {
        self.with(|client| {
            match client
                .ai()
                .bot_routine(&bot_routines::Command::Marks(ask))
                .map_err(|e| Problem::from(link::Failure::Refused(e.code)))?
            {
                bot_routines::Response::Marks { page } => Ok(page),
                _ => Err(Problem::Offline),
            }
        })
    }
}
