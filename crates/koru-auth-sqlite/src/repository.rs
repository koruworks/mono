// SPDX-License-Identifier: MPL-2.0

//! The SQLite implementation of [`FactRepository`].
//!
//! Every write is one `BEGIN IMMEDIATE` transaction, so a batch decides
//! against the same rows it inserts beside: all of it is stored and the
//! workspace's revision moves once, or an error leaves the file exactly as
//! it was. A committed batch is on the disk before the call returns
//! (`synchronous = FULL`), which is what lets the caller acknowledge it.
//!
//! Signed values are stored as the bytes `koru-auth-core` defines for them:
//! a genesis and a fact as their JSON, a binding reference as its v2 bytes.
//! A read decodes each row, checks it against the key it is stored under,
//! and checks that it encodes back to the stored bytes; anything else is
//! [`RepositoryError::Corrupt`] for that one workspace.

use std::collections::BTreeMap;
use std::path::Path;

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::{FactId, SignedFact, SignedGenesis};
use koru_auth_core::repository::{
    Accepted, Batch, CommandOutcome, CommandRecord, FactRepository, MAX_STORED_FACTS,
    MAX_STORED_REFERENCES, NewCommand, RepositoryError, STORED_FORMAT, ScopeEntry, ScopeKey,
    ScopeState, StoredHistory,
};
use koru_auth_core::{BindingEvidenceId, DocumentId, WorkspaceId};
use koru_sqlite::MemoryName;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{DATABASE_FILE, OpenError};

type Result<T> = std::result::Result<T, RepositoryError>;

pub struct Repository {
    connection: Connection,
}

impl Repository {
    /// Open, or create, `auth.db` inside `dir`: the root's `auth` directory.
    pub fn open(dir: &Path) -> std::result::Result<Self, OpenError> {
        Ok(Self {
            connection: crate::db::open(&dir.join(DATABASE_FILE))?,
        })
    }

    /// A private in-memory database at the current schema, for a test that
    /// needs the real repository and no file.
    pub fn open_in_memory() -> std::result::Result<Self, OpenError> {
        Ok(Self {
            connection: crate::db::open_in_memory()?,
        })
    }

    /// Open or join a named in-memory database. It lives while any connection
    /// holds the name, so a test can drop one repository and open the next
    /// over the same rows: a restart, with no file.
    pub fn open_memory(name: &MemoryName) -> std::result::Result<Self, OpenError> {
        Ok(Self {
            connection: crate::db::open_memory(name)?,
        })
    }

    /// The raw connection, for tests that must say something at the SQL
    /// layer: a row damaged behind the repository's back, for one.
    #[cfg(test)]
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql("begin a write to"))
    }
}

fn sql(operation: &'static str) -> impl Fn(rusqlite::Error) -> RepositoryError {
    move |error| RepositoryError::Storage {
        operation,
        detail: error.to_string(),
    }
}

/// The `workspace` row a write decides against.
struct ScopeRow {
    scope: i64,
    state: ScopeState,
    revision: i64,
}

fn state_text(state: ScopeState) -> &'static str {
    match state {
        ScopeState::Pending => "pending",
        ScopeState::Active => "active",
        ScopeState::Retired => "retired",
    }
}

fn state_of(text: &str) -> Result<ScopeState> {
    match text {
        "pending" => Ok(ScopeState::Pending),
        "active" => Ok(ScopeState::Active),
        "retired" => Ok(ScopeState::Retired),
        _ => Err(RepositoryError::Corrupt),
    }
}

fn outcome_text(outcome: CommandOutcome) -> &'static str {
    match outcome {
        CommandOutcome::Accepted => "accepted",
        CommandOutcome::Refused => "refused",
    }
}

fn outcome_of(text: &str) -> Result<CommandOutcome> {
    match text {
        "accepted" => Ok(CommandOutcome::Accepted),
        "refused" => Ok(CommandOutcome::Refused),
        _ => Err(RepositoryError::Corrupt),
    }
}

fn revision_of(revision: i64) -> Result<u64> {
    u64::try_from(revision).map_err(|_| RepositoryError::Corrupt)
}

fn scope_row(connection: &Connection, key: &ScopeKey) -> Result<Option<ScopeRow>> {
    connection
        .query_row(
            "SELECT scope, state, revision FROM workspace
             WHERE workspace_id = ?1 AND governance_id = ?2 AND genesis_id = ?3",
            params![
                key.workspace.as_uuid().as_bytes().as_slice(),
                key.governance.as_uuid().as_bytes().as_slice(),
                key.genesis.0.as_slice(),
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql("read a workspace from"))?
        .map(|(scope, state, revision)| {
            Ok(ScopeRow {
                scope,
                state: state_of(&state)?,
                revision,
            })
        })
        .transpose()
}

fn genesis_bytes(genesis: &SignedGenesis) -> Result<Vec<u8>> {
    serde_json::to_vec(genesis).map_err(|_| RepositoryError::Invalid)
}

fn fact_bytes(fact: &SignedFact) -> Result<Vec<u8>> {
    serde_json::to_vec(fact).map_err(|_| RepositoryError::Invalid)
}

/// One of the two tables that hold signed bytes under a 32-byte id.
struct Signed {
    select: &'static str,
    insert: &'static str,
    count: &'static str,
    limit: usize,
}

const REFERENCES: Signed = Signed {
    select: "SELECT bytes FROM reference WHERE scope = ?1 AND evidence_id = ?2",
    insert: "INSERT INTO reference (scope, evidence_id, bytes, revision) VALUES (?1, ?2, ?3, ?4)",
    count: "SELECT count(*) FROM reference WHERE scope = ?1",
    limit: MAX_STORED_REFERENCES,
};

const FACTS: Signed = Signed {
    select: "SELECT bytes FROM fact WHERE scope = ?1 AND fact_id = ?2",
    insert: "INSERT INTO fact (scope, fact_id, bytes, revision) VALUES (?1, ?2, ?3, ?4)",
    count: "SELECT count(*) FROM fact WHERE scope = ?1",
    limit: MAX_STORED_FACTS,
};

impl Signed {
    /// Store `bytes` under `id` unless they are already there. The same id
    /// with other bytes is a conflict.
    fn put(
        &self,
        tx: &Transaction<'_>,
        scope: i64,
        id: &[u8; 32],
        bytes: &[u8],
        revision: i64,
    ) -> Result<bool> {
        let stored: Option<Vec<u8>> = tx
            .query_row(self.select, params![scope, id.as_slice()], |row| row.get(0))
            .optional()
            .map_err(sql("read a signed row from"))?;
        match stored {
            Some(stored) if stored == bytes => Ok(false),
            Some(_) => Err(RepositoryError::Conflict),
            None => {
                tx.execute(self.insert, params![scope, id.as_slice(), bytes, revision])
                    .map_err(sql("store a signed row in"))?;
                Ok(true)
            }
        }
    }

    fn check_bound(&self, tx: &Transaction<'_>, scope: i64) -> Result<()> {
        let held: i64 = tx
            .query_row(self.count, [scope], |row| row.get(0))
            .map_err(sql("count the rows of"))?;
        if usize::try_from(held).map_or(true, |held| held > self.limit) {
            return Err(RepositoryError::Full);
        }
        Ok(())
    }
}

/// Store the rows of `batch` that are not there yet, tagged `revision`, and
/// answer whether any was added. The bound is checked only when one was.
fn write_rows(
    tx: &Transaction<'_>,
    key: &ScopeKey,
    scope: i64,
    batch: &Batch,
    revision: i64,
) -> Result<bool> {
    let mut references = false;
    for reference in &batch.references {
        let bytes = reference.encode().map_err(|_| RepositoryError::Invalid)?;
        let id = reference.id().map_err(|_| RepositoryError::Invalid)?;
        references |= REFERENCES.put(tx, scope, &id.0, &bytes, revision)?;
    }
    let mut facts = false;
    for fact in &batch.facts {
        if !key.holds(fact) {
            return Err(RepositoryError::Invalid);
        }
        let id = fact.id().map_err(|_| RepositoryError::Invalid)?;
        facts |= FACTS.put(tx, scope, &id.0, &fact_bytes(fact)?, revision)?;
    }
    if references {
        REFERENCES.check_bound(tx, scope)?;
    }
    if facts {
        FACTS.check_bound(tx, scope)?;
    }
    Ok(references || facts)
}

/// Store `command`'s first result, or confirm it is the one already stored.
fn put_command(
    tx: &Transaction<'_>,
    scope: i64,
    command: &NewCommand,
    revision: i64,
) -> Result<()> {
    let stored = tx
        .query_row(
            "SELECT request_digest, outcome, detail FROM command
             WHERE scope = ?1 AND retry_id = ?2",
            params![scope, command.retry.as_slice()],
            |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(sql("read a command from"))?;
    match stored {
        Some((request, outcome, detail)) => {
            if request == command.request
                && outcome == outcome_text(command.outcome)
                && detail == command.detail
            {
                Ok(())
            } else {
                Err(RepositoryError::Conflict)
            }
        }
        None => tx
            .execute(
                "INSERT INTO command (scope, retry_id, request_digest, outcome, revision, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    scope,
                    command.retry.as_slice(),
                    command.request.as_slice(),
                    outcome_text(command.outcome),
                    revision,
                    command.detail,
                ],
            )
            .map(|_| ())
            .map_err(sql("store a command in")),
    }
}

/// One batch into a stored, unretired governance. The caller commits.
fn write_batch(
    tx: &Transaction<'_>,
    key: &ScopeKey,
    row: &ScopeRow,
    batch: &Batch,
    command: Option<&NewCommand>,
) -> Result<Accepted> {
    if row.state == ScopeState::Retired {
        return Err(RepositoryError::Retired);
    }
    let next = row
        .revision
        .checked_add(1)
        .ok_or(RepositoryError::Corrupt)?;
    let advanced = write_rows(tx, key, row.scope, batch, next)?;
    let revision = if advanced {
        tx.execute(
            "UPDATE workspace SET revision = ?2 WHERE scope = ?1",
            params![row.scope, next],
        )
        .map_err(sql("advance a revision in"))?;
        next
    } else {
        row.revision
    };
    if let Some(command) = command {
        put_command(tx, row.scope, command, revision)?;
    }
    Ok(Accepted {
        revision: revision_of(revision)?,
        advanced,
    })
}

fn id16(bytes: Vec<u8>) -> Result<uuid::Uuid> {
    uuid::Uuid::from_slice(&bytes).map_err(|_| RepositoryError::Corrupt)
}

fn id32(bytes: Vec<u8>) -> Result<[u8; 32]> {
    bytes.try_into().map_err(|_| RepositoryError::Corrupt)
}

impl FactRepository for Repository {
    fn install(
        &mut self,
        genesis: &SignedGenesis,
        initial: &Batch,
        state: ScopeState,
    ) -> Result<Accepted> {
        if !state.is_live() {
            return Err(RepositoryError::Transition);
        }
        if genesis.body.governance_format() != STORED_FORMAT {
            return Err(RepositoryError::UnsupportedFormat);
        }
        let key = ScopeKey::of(genesis).map_err(|_| RepositoryError::Invalid)?;
        let bytes = genesis_bytes(genesis)?;
        let tx = self.transaction()?;
        let accepted = match scope_row(&tx, &key)? {
            Some(row) => {
                let stored: Vec<u8> = tx
                    .query_row(
                        "SELECT genesis FROM workspace WHERE scope = ?1",
                        [row.scope],
                        |row| row.get(0),
                    )
                    .map_err(sql("read a genesis from"))?;
                if stored != bytes {
                    return Err(RepositoryError::Conflict);
                }
                write_batch(&tx, &key, &row, initial, None)?
            }
            None => {
                let live: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM workspace
                           WHERE workspace_id = ?1 AND state IN ('pending', 'active'))",
                        [key.workspace.as_uuid().as_bytes().as_slice()],
                        |row| row.get(0),
                    )
                    .map_err(sql("read a workspace from"))?;
                if live {
                    return Err(RepositoryError::LiveGovernance);
                }
                tx.execute(
                    "INSERT INTO workspace
                       (workspace_id, governance_id, genesis_id, genesis, format, state, revision)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                    params![
                        key.workspace.as_uuid().as_bytes().as_slice(),
                        key.governance.as_uuid().as_bytes().as_slice(),
                        key.genesis.0.as_slice(),
                        bytes,
                        STORED_FORMAT,
                        state_text(state),
                    ],
                )
                .map_err(sql("store a workspace in"))?;
                write_rows(&tx, &key, tx.last_insert_rowid(), initial, 0)?;
                Accepted {
                    revision: 0,
                    advanced: true,
                }
            }
        };
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(accepted)
    }

    fn accept(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        command: Option<&NewCommand>,
    ) -> Result<Accepted> {
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        let accepted = write_batch(&tx, key, &row, batch, command)?;
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(accepted)
    }

    fn replace(&mut self, key: &ScopeKey, batch: &Batch) -> Result<Accepted> {
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        if row.state == ScopeState::Retired {
            return Err(RepositoryError::Retired);
        }
        let next = row
            .revision
            .checked_add(1)
            .ok_or(RepositoryError::Corrupt)?;
        tx.execute("DELETE FROM fact WHERE scope = ?1", params![row.scope])
            .map_err(sql("replace the facts in"))?;
        tx.execute("DELETE FROM reference WHERE scope = ?1", params![row.scope])
            .map_err(sql("replace the references in"))?;
        write_rows(&tx, key, row.scope, batch, next)?;
        tx.execute(
            "UPDATE workspace SET revision = ?2 WHERE scope = ?1",
            params![row.scope, next],
        )
        .map_err(sql("advance a revision in"))?;
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(Accepted {
            revision: revision_of(next)?,
            advanced: true,
        })
    }

    fn remove(&mut self, key: &ScopeKey) -> Result<()> {
        let tx = self.transaction()?;
        let Some(row) = scope_row(&tx, key)? else {
            return Ok(());
        };
        for table in ["command", "fact", "reference", "workspace"] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE scope = ?1"),
                params![row.scope],
            )
            .map_err(sql("remove a governance from"))?;
        }
        tx.commit().map_err(sql("commit a write to"))
    }

    fn set_state(&mut self, key: &ScopeKey, state: ScopeState) -> Result<Accepted> {
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        if row.state == state {
            return Ok(Accepted {
                revision: revision_of(row.revision)?,
                advanced: false,
            });
        }
        if !matches!(
            (row.state, state),
            (ScopeState::Pending, ScopeState::Active)
                | (ScopeState::Pending, ScopeState::Retired)
                | (ScopeState::Active, ScopeState::Retired)
        ) {
            return Err(RepositoryError::Transition);
        }
        let next = row
            .revision
            .checked_add(1)
            .ok_or(RepositoryError::Corrupt)?;
        tx.execute(
            "UPDATE workspace SET state = ?2, revision = ?3 WHERE scope = ?1",
            params![row.scope, state_text(state), next],
        )
        .map_err(sql("change a state in"))?;
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(Accepted {
            revision: revision_of(next)?,
            advanced: true,
        })
    }

    fn scopes(&self) -> Result<Vec<ScopeEntry>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT workspace_id, governance_id, genesis_id, state, revision
                 FROM workspace ORDER BY scope",
            )
            .map_err(sql("read the workspaces of"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(sql("read the workspaces of"))?;
        let mut entries = Vec::new();
        for row in rows {
            let (workspace, governance, genesis, state, revision) =
                row.map_err(sql("read the workspaces of"))?;
            entries.push(ScopeEntry {
                key: ScopeKey {
                    workspace: WorkspaceId::from_uuid(id16(workspace)?),
                    governance: DocumentId::from_uuid(id16(governance)?),
                    genesis: FactId(id32(genesis)?),
                },
                state: state_of(&state)?,
                revision: revision_of(revision)?,
            });
        }
        Ok(entries)
    }

    fn history(&self, key: &ScopeKey) -> Result<Option<StoredHistory>> {
        let Some(row) = scope_row(&self.connection, key)? else {
            return Ok(None);
        };
        let stored: Vec<u8> = self
            .connection
            .query_row(
                "SELECT genesis FROM workspace WHERE scope = ?1",
                [row.scope],
                |row| row.get(0),
            )
            .map_err(sql("read a genesis from"))?;
        let genesis: SignedGenesis =
            serde_json::from_slice(&stored).map_err(|_| RepositoryError::Corrupt)?;
        if genesis.body.governance_format() != STORED_FORMAT
            || ScopeKey::of(&genesis).ok() != Some(*key)
            || genesis_bytes(&genesis).ok().as_deref() != Some(stored.as_slice())
        {
            return Err(RepositoryError::Corrupt);
        }
        let mut references = BTreeMap::new();
        for (id, bytes) in signed_rows(
            &self.connection,
            "SELECT evidence_id, bytes FROM reference WHERE scope = ?1 ORDER BY evidence_id",
            row.scope,
        )? {
            let reference =
                BindingReference::decode(&bytes).map_err(|_| RepositoryError::Corrupt)?;
            if reference.id().ok() != Some(BindingEvidenceId(id))
                || reference.encode().ok().as_deref() != Some(bytes.as_slice())
            {
                return Err(RepositoryError::Corrupt);
            }
            references.insert(BindingEvidenceId(id), reference);
        }
        let mut facts = BTreeMap::new();
        for (id, bytes) in signed_rows(
            &self.connection,
            "SELECT fact_id, bytes FROM fact WHERE scope = ?1 ORDER BY fact_id",
            row.scope,
        )? {
            let fact: SignedFact =
                serde_json::from_slice(&bytes).map_err(|_| RepositoryError::Corrupt)?;
            if !key.holds(&fact)
                || fact.id().ok() != Some(FactId(id))
                || fact_bytes(&fact).ok().as_deref() != Some(bytes.as_slice())
            {
                return Err(RepositoryError::Corrupt);
            }
            facts.insert(FactId(id), fact);
        }
        if references.len() > MAX_STORED_REFERENCES || facts.len() > MAX_STORED_FACTS {
            return Err(RepositoryError::Corrupt);
        }
        Ok(Some(StoredHistory {
            key: *key,
            state: row.state,
            revision: revision_of(row.revision)?,
            genesis,
            references,
            facts,
        }))
    }

    fn command(&self, key: &ScopeKey, retry: [u8; 16]) -> Result<Option<CommandRecord>> {
        let Some(row) = scope_row(&self.connection, key)? else {
            return Err(RepositoryError::UnknownScope);
        };
        self.connection
            .query_row(
                "SELECT request_digest, outcome, revision, detail FROM command
                 WHERE scope = ?1 AND retry_id = ?2",
                params![row.scope, retry.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql("read a command from"))?
            .map(|(request, outcome, revision, detail)| {
                Ok(CommandRecord {
                    retry,
                    request: id32(request)?,
                    outcome: outcome_of(&outcome)?,
                    revision: revision_of(revision)?,
                    detail,
                })
            })
            .transpose()
    }
}

/// Every `(id, bytes)` row of one workspace, in id order.
fn signed_rows(
    connection: &Connection,
    query: &'static str,
    scope: i64,
) -> Result<Vec<([u8; 32], Vec<u8>)>> {
    let mut statement = connection
        .prepare(query)
        .map_err(sql("read the signed rows of"))?;
    let rows = statement
        .query_map([scope], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .map_err(sql("read the signed rows of"))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, bytes) = row.map_err(sql("read the signed rows of"))?;
        out.push((id32(id)?, bytes));
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
