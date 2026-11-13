// SPDX-License-Identifier: MPL-2.0

//! Typing-rate commits on a page of 5,000 rows, shared against private.
//!
//! Ignored by default: a measurement, not a pass/fail check. Run with
//! `cargo test -p koru-store-sqlite --lib typing_on_a_large_page -- --ignored
//! --nocapture` and read the printed table. In-memory SQLite: this is Store
//! work per keystroke (admission, import, journal append), not disk or fsync
//! latency.

use super::*;
use koru_store_core::collaboration::Generation;
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context, Target,
};
use std::time::{Duration, Instant};

const ROWS: usize = 5_000;
const KEYSTROKES: usize = 300;

fn page_with_rows(peer: u64) -> loro::LoroDoc {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(peer).unwrap();
    let rows = doc.get_movable_list("rows");
    for row in 0..ROWS {
        let text = rows.insert_container(row, loro::LoroText::new()).unwrap();
        text.insert(0, &format!("Row {row}: the quick brown fox jumps over"))
            .unwrap();
    }
    doc.commit();
    doc
}

/// One keystroke from a client replica: one character into the middle row.
fn keystroke(client: &loro::LoroDoc, n: usize) -> Vec<u8> {
    let before = client.oplog_vv();
    let rows = client.get_movable_list("rows");
    let row = rows
        .get(ROWS / 2)
        .unwrap()
        .into_container()
        .unwrap()
        .into_text()
        .unwrap();
    row.insert(0, if n % 2 == 0 { "a" } else { "b" }).unwrap();
    client.commit();
    client.export(loro::ExportMode::updates(&before)).unwrap()
}

struct Stats {
    label: &'static str,
    samples: Vec<Duration>,
}

impl Stats {
    fn print(mut self) {
        self.samples.sort();
        let n = self.samples.len();
        let total: Duration = self.samples.iter().sum();
        let us = |d: Duration| d.as_secs_f64() * 1e6;
        println!(
            "{:<44} n={n:<4} mean={:>9.1}us p50={:>9.1}us p95={:>9.1}us max={:>9.1}us",
            self.label,
            us(total / n as u32),
            us(self.samples[n / 2]),
            us(self.samples[n * 95 / 100]),
            us(self.samples[n - 1]),
        );
    }
}

fn type_through_store(
    f: &mut Fixture,
    workspace: koru_store_core::WorkspaceId,
    page: koru_store_core::DocumentId,
    client: &loro::LoroDoc,
    label: &'static str,
) -> Stats {
    let publication = (workspace == f.workspace).then(|| f.publication(page).unwrap());
    let mut samples = Vec::with_capacity(KEYSTROKES);
    for n in 0..=KEYSTROKES {
        let frame = keystroke(client, n);
        let started = Instant::now();
        {
            let mut store = match &publication {
                Some(publication) => f.store.local_client_with_publication(publication.clone()),
                None => f.store.local_client(),
            };
            store
                .apply_update(workspace, page, frame, at(), UpdateOrigin::Store)
                .unwrap();
        }
        f.store.local_client().flush(workspace, page, at()).unwrap();
        // The first keystroke loads the page; the rest are typing.
        if n > 0 {
            samples.push(started.elapsed());
        }
    }
    Stats { label, samples }
}

#[test]
#[ignore = "measurement; run with --ignored --nocapture"]
fn typing_on_a_large_page_shared_against_private() {
    let mut f = Fixture::new();
    let big = page_with_rows(501);
    let all = big.export(loro::ExportMode::all_updates()).unwrap();

    // Private baseline: the same page in a private workspace of the same Store.
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let private_page = f
        .store
        .local_client()
        .create_document(private, "Big", "page", None, None, at())
        .unwrap()
        .0;
    // The same history as the shared page: its seed text, then the rows.
    f.store
        .local_client()
        .apply_update(
            private,
            private_page,
            f.source.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.store
        .local_client()
        .apply_update(
            private,
            private_page,
            all.clone(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.store
        .local_client()
        .flush(private, private_page, at())
        .unwrap();

    // Shared: the same rows written into the shared page by its Owner.
    let (workspace, page) = (f.workspace, f.page);
    let publication = f.publication(page).unwrap();
    f.store
        .local_client_with_publication(publication.clone())
        .apply_update(workspace, page, all.clone(), at(), UpdateOrigin::Store)
        .unwrap();
    f.store.local_client().flush(workspace, page, at()).unwrap();

    let private_client = big.fork();
    private_client.set_peer_id(601).unwrap();
    let shared_client = big.fork();
    shared_client.set_peer_id(602).unwrap();

    let private_stats = type_through_store(
        &mut f,
        private,
        private_page,
        &private_client,
        "private page, apply+flush",
    );
    let shared_stats = type_through_store(
        &mut f,
        workspace,
        page,
        &shared_client,
        "shared page, local member apply+flush",
    );

    // The first keystroke after governance moves pays the replay+project.
    let (_, _) = f.member(koru_store_core::collaboration::Role::Viewer);
    let frame = keystroke(&shared_client, 1);
    let started = Instant::now();
    f.store
        .local_client_with_publication(publication)
        .apply_update(workspace, page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    f.store.local_client().flush(workspace, page, at()).unwrap();
    let miss = Stats {
        label: "shared, first keystroke after a fact",
        samples: vec![started.elapsed()],
    };

    // The same on governance format 3, whose history verifies from the unit
    // under its pins: still once per governance position, never per
    // keystroke, so typing costs what it does on the formats before it.
    let mut p = Fixture::format_three();
    let pinned_publication = p.publication(p.page).unwrap();
    p.store
        .local_client_with_publication(pinned_publication.clone())
        .apply_update(p.workspace, p.page, all.clone(), at(), UpdateOrigin::Store)
        .unwrap();
    p.store
        .local_client()
        .flush(p.workspace, p.page, at())
        .unwrap();
    let pinned_client = big.fork();
    pinned_client.set_peer_id(604).unwrap();
    let (pinned_workspace, pinned_page) = (p.workspace, p.page);
    let pinned_stats = type_through_store(
        &mut p,
        pinned_workspace,
        pinned_page,
        &pinned_client,
        "format 3 shared page, local member apply+flush",
    );
    let (_, _) = p.member(koru_store_core::collaboration::Role::Viewer);
    let frame = keystroke(&pinned_client, 1);
    let started = Instant::now();
    p.store
        .local_client_with_publication(pinned_publication)
        .apply_update(
            pinned_workspace,
            pinned_page,
            frame,
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    p.store
        .local_client()
        .flush(pinned_workspace, pinned_page, at())
        .unwrap();
    let pinned_miss = Stats {
        label: "format 3, first keystroke after a fact",
        samples: vec![started.elapsed()],
    };

    // The scoped path's fork-per-batch, for comparison: not on the keystroke
    // path any more, and measured on its own Store so its stale live cache
    // does not matter.
    let mut g = Fixture::new();
    g.store
        .local_client()
        .apply_update(g.workspace, g.page, all, at(), UpdateOrigin::Store)
        .unwrap();
    g.store
        .local_client()
        .flush(g.workspace, g.page, at())
        .unwrap();
    let scoped_client = big.fork();
    scoped_client.set_peer_id(603).unwrap();
    let target = Target {
        workspace: g.workspace,
        resource: g.page,
        genesis: g.genesis.id().unwrap(),
    };
    let context = Context {
        target,
        actor: g.owner.clone(),
        generation: Generation::Initial,
        ceiling: Ceiling::Write,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    };
    let mut samples = Vec::new();
    for n in 0..60 {
        let frame = keystroke(&scoped_client, n);
        let started = Instant::now();
        g.store
            .commit_shared_content(
                target,
                &context,
                ContentBatch {
                    frames: vec![frame],
                    reported_author: None,
                },
                g.keys.as_ref(),
                at(),
            )
            .unwrap();
        samples.push(started.elapsed());
    }
    let scoped = Stats {
        label: "scoped commit_shared_content (fork/batch)",
        samples,
    };

    println!("rows={ROWS} keystrokes={KEYSTROKES}");
    private_stats.print();
    shared_stats.print();
    miss.print();
    pinned_stats.print();
    pinned_miss.print();
    scoped.print();
}
