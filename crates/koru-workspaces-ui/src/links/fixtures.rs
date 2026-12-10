// SPDX-License-Identifier: MPL-2.0

//! Host tests exercise the actual inbox and wake boundary without a worker,
//! filesystem, gateway, or credentials.

use super::*;

pub struct WorkspaceFixture {
    orders: Receiver<Command>,
    answers: Sender<Answer>,
    flags: Arc<CatalogFlags>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl WorkspaceLinks {
    pub fn fixture(wake: Arc<dyn Fn() + Send + Sync>) -> (Self, WorkspaceFixture) {
        let (commands, orders) = channel();
        let (answers_out, answers) = channel();
        let flags = Arc::new(CatalogFlags::default());
        let fixture = WorkspaceFixture {
            orders,
            answers: answers_out,
            flags: flags.clone(),
            wake,
        };
        let links = Self {
            live: Some(Live {
                commands,
                answers,
                flags,
                ended: std::cell::Cell::new(false),
                awaiting: RefCell::default(),
                started: Started::default(),
                reopen: None,
                busy: Arc::default(),
                _inert_orders: None,
                _inert_answers: None,
            }),
        };
        (links, fixture)
    }
}

impl WorkspaceFixture {
    pub fn settle_join_status(&self, status: koru_api_client::WorkspaceJoinStatus) {
        let command = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Join(command) => Some(command),
                _ => None,
            })
            .expect("a Join command");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Join(crate::joins::fixture_status(command, status))
        ));
    }
    /// Host layout projection only; it performs no verification or transport.
    pub fn settle_join_preview(
        &self,
        preview: koru_api_client::WorkspaceJoinPreview,
        page: koru_api_client::WorkspaceJoinPage,
    ) {
        let command = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Join(command) => Some(command),
                _ => None,
            })
            .expect("a Join command");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Join(crate::joins::fixture_preview(command, preview, page))
        ));
    }
    /// A typed inbox projection for host layout/state tests, never bearer proof.
    pub fn settle_invitation(
        &self,
        result: koru_store_core::Result<crate::invitations::Phase>,
        cloud_enabled: Option<bool>,
    ) {
        let command = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Invitation(command) => Some(command),
                _ => None,
            })
            .expect("an invitation command");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Invitation(crate::invitations::fixture_reply(
                command,
                result,
                cloud_enabled
            ))
        ));
    }
    /// Feed the real first-share inbox without a Store or network.
    pub fn settle_sharing(
        &self,
        result: koru_store_core::Result<koru_api_client::WorkspaceSharing>,
        name: Option<String>,
        color: Option<String>,
        capable: bool,
    ) -> Option<koru_api_client::ShareWorkspace> {
        let command = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Sharing(command) => Some(command),
                _ => None,
            })
            .expect("a sharing command");
        let (ticket, workspace, attempt) = match command {
            crate::sharing::Command::Read {
                ticket, workspace, ..
            } => (ticket, workspace, None),
            crate::sharing::Command::Publish {
                ticket,
                workspace,
                attempt,
                ..
            } => (ticket, workspace, Some(attempt)),
            crate::sharing::Command::Change {
                ticket, workspace, ..
            }
            | crate::sharing::Command::Fetch {
                ticket, workspace, ..
            } => (ticket, workspace, None),
        };
        let result = result.map(|status| crate::sharing::Observation {
            status,
            name,
            icon: None,
            color,
            capable,
            change: None,
            absent: None,
        });
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Sharing(crate::sharing::Reply {
                ticket,
                workspace,
                result
            })
        ));
        attempt
    }
    /// Answer the pending member change with `outcome` and the sharing that
    /// follows it, as the Store would; returns the action that was asked.
    pub fn settle_member_change(
        &self,
        outcome: koru_api_client::MemberChangeOutcome,
        sharing: koru_api_client::WorkspaceSharing,
    ) -> koru_api_client::MemberAction {
        let (ticket, workspace, change) = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Sharing(crate::sharing::Command::Change {
                    ticket,
                    workspace,
                    change,
                }) => Some((ticket, workspace, change)),
                _ => None,
            })
            .expect("a member change");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Sharing(crate::sharing::Reply {
                ticket,
                workspace,
                result: Ok(crate::sharing::Observation {
                    status: sharing,
                    name: None,
                    icon: None,
                    color: None,
                    capable: true,
                    change: Some((change.action, outcome)),
                    absent: None,
                }),
            })
        ));
        change.action
    }
    /// Answer the sharing probe this link asked at construction: `granted`
    /// says whether the session holds `workspace.sharing`.
    pub fn settle_sharing_probe(&self, granted: bool) {
        assert!(
            self.orders
                .try_iter()
                .any(|command| matches!(command, Command::ProbeSharing)),
            "the sharing probe was never asked"
        );
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::SharingAuthorization(if granted {
                Authorization::Vouched
            } else {
                Authorization::Refused
            })
        ));
    }
    pub fn settle_availability(
        &self,
        result: koru_store_core::errors::Result<koru_api_client::EnsuredWorkspace>,
    ) -> (ProfileId, String, u64) {
        let (id, owner, name, attempt) = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Keyed(id, command) => match *command {
                    Command::EnsureLive {
                        owner,
                        name,
                        attempt,
                    } => Some((id, owner, name, attempt)),
                    _ => None,
                },
                _ => None,
            })
            .expect("the window sent an availability command");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Settled(id, Box::new(Answer::WorkspaceEnsured { attempt, result }))
        ));
        (owner, name, attempt)
    }

    /// Answer the window's next creation command the way its worker does:
    /// `execute` stands for `Request::execute`, typically through the
    /// production `Request::execute_with` seam. Returns what was sent.
    pub fn settle_creation(
        &self,
        execute: impl FnOnce(koru_api_client::creation::Request) -> koru_api_client::creation::Outcome,
    ) -> koru_api_client::creation::Request {
        let (id, request) = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Keyed(id, command) => match *command {
                    Command::Create(request) => Some((id, request)),
                    _ => None,
                },
                _ => None,
            })
            .expect("the window sent a creation command");
        let sent = request.clone();
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Settled(id, Box::new(Answer::Created(execute(request))))
        ));
        sent
    }

    pub fn catalog(&self, rows: Vec<Row>) {
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Catalog(rows)
        ));
    }

    pub fn invalidate(&self) {
        invalidate_and_wake(&self.flags, &*self.wake, CatalogChange::Workspaces);
    }

    /// Supply the receipt for the next actual keyed request from the host.
    pub fn settle_catalog(&self, rows: Vec<Row>) {
        let id = self
            .orders
            .try_iter()
            .find_map(|command| match command {
                Command::Keyed(id, _) => Some(id),
                _ => None,
            })
            .expect("the window sent a keyed command");
        assert!(publish_answer(
            &self.answers,
            &*self.wake,
            Answer::Settled(id, Box::new(Answer::Catalog(rows)))
        ));
    }

    /// Count catalog fetches since the previous call. For read-only fixtures.
    pub fn take_catalog_requests(&self) -> usize {
        self.orders
            .try_iter()
            .filter(|command| matches!(command, Command::Catalog))
            .count()
    }
}
