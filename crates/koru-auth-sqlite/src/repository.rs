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
//!
//! A decided operation's batch is one blob of those same bytes: references
//! then facts, each a count and then length-prefixed values in id order
//! ([`operation_bytes`]). One encoding for one batch, so a repeat compares
//! bytes, and read back exactly as the `reference` and `fact` rows are.

use std::collections::BTreeMap;
use std::path::Path;

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::{FactId, Generation, SignedFact, SignedGenesis};
use koru_auth_core::repository::{
    Accepted, Batch, CommandOutcome, CommandRecord, FactRepository, MAX_STORED_FACTS,
    MAX_STORED_REFERENCES, NewCommand, Operation, RepositoryError, STORED_FORMAT, ScopeEntry,
    ScopeKey, ScopeState, StoredHistory,
};
use koru_auth_core::{BindingEvidenceId, DocumentId, ProfileId, WorkspaceId};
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

/// The most decided operations one workspace's governance may hold at once:
/// the coarse guard against a writer that decides and never commits.
const MAX_OPERATIONS: usize = MAX_STORED_FACTS;

fn put_len(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let len = u32::try_from(len).map_err(|_| RepositoryError::Invalid)?;
    out.extend_from_slice(&len.to_be_bytes());
    Ok(())
}

/// `batch` as one blob: its references and then its facts, each a 4-byte
/// big-endian count followed by every value, in id order, as a 4-byte
/// big-endian length and the bytes its own table stores. One id carrying
/// two different values is not one batch.
fn operation_bytes(key: &ScopeKey, batch: &Batch) -> Result<Vec<u8>> {
    let mut references = BTreeMap::new();
    for reference in &batch.references {
        let id = reference.id().map_err(|_| RepositoryError::Invalid)?;
        let bytes = reference.encode().map_err(|_| RepositoryError::Invalid)?;
        match references.get(&id.0) {
            Some(held) if *held != bytes => return Err(RepositoryError::Invalid),
            Some(_) => {}
            None => {
                references.insert(id.0, bytes);
            }
        }
    }
    let mut facts = BTreeMap::new();
    for fact in &batch.facts {
        if !key.holds(fact) {
            return Err(RepositoryError::Invalid);
        }
        let id = fact.id().map_err(|_| RepositoryError::Invalid)?;
        let bytes = fact_bytes(fact)?;
        match facts.get(&id.0) {
            Some(held) if *held != bytes => return Err(RepositoryError::Invalid),
            Some(_) => {}
            None => {
                facts.insert(id.0, bytes);
            }
        }
    }
    if references.len() > MAX_STORED_REFERENCES || facts.len() > MAX_STORED_FACTS {
        return Err(RepositoryError::Full);
    }
    let mut out = Vec::new();
    for values in [&references, &facts] {
        put_len(&mut out, values.len())?;
        for bytes in values.values() {
            put_len(&mut out, bytes.len())?;
            out.extend_from_slice(bytes);
        }
    }
    Ok(out)
}

/// Reads [`operation_bytes`] back. Anything short, long or out of bounds is
/// damage.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.0.len() < len {
            return Err(RepositoryError::Corrupt);
        }
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(head)
    }

    fn len(&mut self) -> Result<usize> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| RepositoryError::Corrupt)?;
        usize::try_from(u32::from_be_bytes(bytes)).map_err(|_| RepositoryError::Corrupt)
    }

    fn values(&mut self, bound: usize) -> Result<Vec<&'a [u8]>> {
        let count = self.len()?;
        if count > bound {
            return Err(RepositoryError::Corrupt);
        }
        (0..count)
            .map(|_| {
                let len = self.len()?;
                self.take(len)
            })
            .collect()
    }
}

/// A decided operation's batch, checked as [`FactRepository::history`]
/// checks the `reference` and `fact` rows: each value decodes, encodes back
/// to exactly its bytes and comes in id order, and each fact names this
/// governance. Nothing is verified.
fn operation_batch(key: &ScopeKey, bytes: &[u8]) -> Result<Batch> {
    let mut reader = Reader(bytes);
    let references = reader.values(MAX_STORED_REFERENCES)?;
    let facts = reader.values(MAX_STORED_FACTS)?;
    if !reader.0.is_empty() {
        return Err(RepositoryError::Corrupt);
    }
    let mut batch = Batch::default();
    let mut last: Option<[u8; 32]> = None;
    for bytes in references {
        let reference = BindingReference::decode(bytes).map_err(|_| RepositoryError::Corrupt)?;
        let id = reference.id().map_err(|_| RepositoryError::Corrupt)?.0;
        if reference.encode().ok().as_deref() != Some(bytes) || last.is_some_and(|last| last >= id)
        {
            return Err(RepositoryError::Corrupt);
        }
        last = Some(id);
        batch.references.push(reference);
    }
    let mut last: Option<[u8; 32]> = None;
    for bytes in facts {
        let fact: SignedFact =
            serde_json::from_slice(bytes).map_err(|_| RepositoryError::Corrupt)?;
        let id = fact.id().map_err(|_| RepositoryError::Corrupt)?.0;
        if !key.holds(&fact)
            || fact_bytes(&fact).ok().as_deref() != Some(bytes)
            || last.is_some_and(|last| last >= id)
        {
            return Err(RepositoryError::Corrupt);
        }
        last = Some(id);
        batch.facts.push(fact);
    }
    Ok(batch)
}

/// Whether `batch` holds the fact `grant`.
fn holds_grant(batch: &Batch, grant: FactId) -> bool {
    batch.facts.iter().any(|fact| fact.id().ok() == Some(grant))
}

/// Delete the decided operations `settled` of one workspace. The caller
/// commits.
fn delete_operations(tx: &Transaction<'_>, scope: i64, settled: &[FactId]) -> Result<()> {
    for grant in settled {
        tx.execute(
            "DELETE FROM operation WHERE scope = ?1 AND fact_id = ?2",
            params![scope, grant.0.as_slice()],
        )
        .map_err(sql("settle an operation in"))?;
    }
    Ok(())
}

/// A generation as `untold_removal` stores it: a tag and a fact id.
fn generation_bytes(generation: Generation) -> Vec<u8> {
    let mut out = Vec::with_capacity(33);
    match generation {
        Generation::Initial => {
            out.push(0);
            out.extend_from_slice(&[0; 32]);
        }
        Generation::Granted(id) => {
            out.push(1);
            out.extend_from_slice(&id.0);
        }
    }
    out
}

fn generation_of(bytes: &[u8]) -> Result<Generation> {
    match bytes.split_first() {
        Some((0, rest)) if rest == [0; 32] => Ok(Generation::Initial),
        Some((1, rest)) if rest.len() == 32 && rest != [0; 32] => Ok(Generation::Granted(FactId(
            rest.try_into().map_err(|_| RepositoryError::Corrupt)?,
        ))),
        _ => Err(RepositoryError::Corrupt),
    }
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
        // A decided Grant the rebuilt record holds is finalized by storing
        // it; one it lacks is not part of the record.
        tx.execute("DELETE FROM operation WHERE scope = ?1", params![row.scope])
            .map_err(sql("replace the operations in"))?;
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
        for table in [
            "untold_removal",
            "operation",
            "command",
            "fact",
            "reference",
            "workspace",
        ] {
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
        if state == ScopeState::Retired {
            tx.execute("DELETE FROM operation WHERE scope = ?1", [row.scope])
                .map_err(sql("change a state in"))?;
        }
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(Accepted {
            revision: revision_of(next)?,
            advanced: true,
        })
    }

    fn decide(&mut self, key: &ScopeKey, operation: &Operation) -> Result<bool> {
        let batch = operation_bytes(key, &operation.batch)?;
        if !holds_grant(&operation.batch, operation.grant) {
            return Err(RepositoryError::Invalid);
        }
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        if row.state == ScopeState::Retired {
            return Err(RepositoryError::Retired);
        }
        let stored = tx
            .query_row(
                "SELECT scope, batch, incarnation FROM operation WHERE fact_id = ?1",
                [operation.grant.0.as_slice()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql("read an operation from"))?;
        let written = match stored {
            Some((scope, stored, incarnation)) if scope == row.scope && stored == batch => {
                if incarnation == operation.incarnation {
                    false
                } else {
                    // The same decision again from a later run: that run's
                    // now, so its own reconcile does not fail it.
                    tx.execute(
                        "UPDATE operation SET incarnation = ?2 WHERE fact_id = ?1",
                        params![
                            operation.grant.0.as_slice(),
                            operation.incarnation.as_slice()
                        ],
                    )
                    .map_err(sql("store an operation in"))?;
                    true
                }
            }
            Some(_) => return Err(RepositoryError::Conflict),
            None => {
                let held: i64 = tx
                    .query_row(
                        "SELECT count(*) FROM operation WHERE scope = ?1",
                        [row.scope],
                        |row| row.get(0),
                    )
                    .map_err(sql("count the rows of"))?;
                if usize::try_from(held).map_or(true, |held| held >= MAX_OPERATIONS) {
                    return Err(RepositoryError::Full);
                }
                tx.execute(
                    "INSERT INTO operation (fact_id, scope, kind, batch, incarnation)
                     VALUES (?1, ?2, 'admission', ?3, ?4)",
                    params![
                        operation.grant.0.as_slice(),
                        row.scope,
                        batch,
                        operation.incarnation.as_slice()
                    ],
                )
                .map_err(sql("store an operation in"))?;
                true
            }
        };
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(written)
    }

    fn settle(&mut self, key: &ScopeKey, batch: &Batch, settled: &[FactId]) -> Result<Accepted> {
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        let accepted = write_batch(&tx, key, &row, batch, None)?;
        delete_operations(&tx, row.scope, settled)?;
        tx.commit().map_err(sql("commit a write to"))?;
        Ok(accepted)
    }

    fn set_untold(
        &mut self,
        key: &ScopeKey,
        profile: ProfileId,
        generation: Option<Generation>,
    ) -> Result<()> {
        let tx = self.transaction()?;
        let row = scope_row(&tx, key)?.ok_or(RepositoryError::UnknownScope)?;
        let profile_bytes = *profile.as_uuid().as_bytes();
        match generation {
            Some(generation) => tx.execute(
                "INSERT INTO untold_removal (scope, profile_id, generation) VALUES (?1, ?2, ?3)
                 ON CONFLICT (scope, profile_id) DO UPDATE SET generation = excluded.generation",
                params![
                    row.scope,
                    profile_bytes.as_slice(),
                    generation_bytes(generation)
                ],
            ),
            None => tx.execute(
                "DELETE FROM untold_removal WHERE scope = ?1 AND profile_id = ?2",
                params![row.scope, profile_bytes.as_slice()],
            ),
        }
        .map_err(sql("store an untold removal in"))?;
        tx.commit().map_err(sql("commit a write to"))
    }

    fn untold(&self, key: &ScopeKey, profile: ProfileId) -> Result<Option<Generation>> {
        let Some(row) = scope_row(&self.connection, key)? else {
            return Err(RepositoryError::UnknownScope);
        };
        self.connection
            .query_row(
                "SELECT generation FROM untold_removal WHERE scope = ?1 AND profile_id = ?2",
                params![row.scope, profile.as_uuid().as_bytes().as_slice()],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(sql("read an untold removal from"))?
            .map(|bytes| generation_of(&bytes))
            .transpose()
    }

    fn operations(&self, key: &ScopeKey) -> Result<Vec<Operation>> {
        let Some(row) = scope_row(&self.connection, key)? else {
            return Ok(Vec::new());
        };
        let mut statement = self
            .connection
            .prepare(
                "SELECT fact_id, kind, batch, incarnation FROM operation
                 WHERE scope = ?1 ORDER BY fact_id",
            )
            .map_err(sql("read the operations of"))?;
        let rows = statement
            .query_map([row.scope], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })
            .map_err(sql("read the operations of"))?;
        let mut operations = Vec::new();
        for row in rows {
            let (grant, kind, batch, incarnation) = row.map_err(sql("read the operations of"))?;
            let grant = FactId(id32(grant)?);
            let batch = operation_batch(key, &batch)?;
            if kind != "admission" || !holds_grant(&batch, grant) {
                return Err(RepositoryError::Corrupt);
            }
            operations.push(Operation {
                grant,
                batch,
                incarnation: incarnation
                    .try_into()
                    .map_err(|_| RepositoryError::Corrupt)?,
            });
        }
        if operations.len() > MAX_OPERATIONS {
            return Err(RepositoryError::Corrupt);
        }
        Ok(operations)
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
