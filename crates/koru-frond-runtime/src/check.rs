// SPDX-License-Identifier: MPL-2.0

//! **`koru --frond-check`**: run a Frond with no Koru around it and say what
//! is wrong with it, for whoever, or whatever, is writing it.
//!
//! It is loaded over a workspace made up in memory, drawn with something in
//! it and with nothing in it, in every language, and then used: each control
//! it shows is pressed once, and each it shows after that. The codes are the
//! ones a window shows ([`Code`](crate::Code)), with the words below for what
//! is only worth a warning.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;

use crate::error::FrondError;
use crate::event::{FrondEvent, HostCommand, OpenedBy};
use crate::host_data::FrondWorkspaceSnapshot;
use crate::mock_host::FrondMockHost;
use crate::runtime::FrondEngine;
use crate::source::{Bundle, FrondSource};
use crate::tree::{FrondTree, Node, SlotName, TreeCounts};

/// There are no words for a language Koru speaks. English is shown.
pub const LOCALE_MISSING: &str = "locale_missing";
/// A language lacks words English has. English is shown for them.
pub const LOCALE_INCOMPLETE: &str = "locale_incomplete";

/// A language to draw the Frond in.
#[derive(Copy, Clone, Debug)]
pub struct Tongue<'a> {
    pub tag: &'a str,
    pub rtl: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Failed,
}

/// What `--frond-check` prints. **Read by programs**: fields are added, never
/// renamed.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frond: Option<Subject>,
    pub errors: Vec<Problem>,
    /// These do not stop a Frond from opening.
    pub warnings: Vec<Problem>,
    pub ran: Ran,
}

#[derive(Clone, Debug, Serialize)]
pub struct Subject {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    /// Where it was thrown, when that is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// What was being done: `load`, `render`, `reload`, or the event.
    pub during: String,
}

/// How much was tried.
#[derive(Copy, Clone, Debug, Default, Serialize)]
pub struct Ran {
    pub renders: usize,
    pub events: usize,
    pub nodes: usize,
    pub rows: usize,
    pub elapsed_ms: u64,
}

impl Problem {
    fn new(error: &FrondError, during: &str) -> Self {
        Self {
            code: error.code.as_str(),
            message: error.detail.clone(),
            file: error.at.as_ref().map(|at| at.file.clone()),
            line: error.at.as_ref().map(|at| at.line),
            column: error.at.as_ref().map(|at| at.column),
            during: during.to_owned(),
        }
    }

    fn warning(code: &'static str, message: String, tag: &str) -> Self {
        Self {
            code,
            message,
            file: Some(format!("locales/{tag}.json")),
            line: None,
            column: None,
            during: "load".to_owned(),
        }
    }
}

/// The most events one check sends. A tree can offer thousands of controls,
/// and the hundredth button says little the first did not.
const MOST_EVENTS: usize = 200;
/// How many rows of a list are tried at once.
const ROWS_TRIED: usize = 4;

/// Try a Frond in each of `tongues`, the first of them with everything.
pub fn check(source: &dyn FrondSource, tongues: &[Tongue<'_>]) -> Report {
    let began = Instant::now();
    let mut run = Run::default();
    let mut frond = None;
    match Bundle::load(source) {
        Err(error) => run.fail(&error, "load"),
        Ok(bundle) => {
            frond = Some(Subject {
                id: bundle.manifest.id.clone(),
                name: bundle.manifest.name.clone(),
                version: bundle.manifest.version.clone(),
            });
            run.words(&bundle, tongues);
            let bundle = Arc::new(bundle);
            for (at, tongue) in tongues.iter().enumerate() {
                let filled = in_tongue(&FrondMockHost::small(), *tongue);
                run.tried(&bundle, filled, at == 0);
                if at == 0 {
                    let empty = in_tongue(&FrondMockHost::empty(), *tongue);
                    run.tried(&bundle, empty, true);
                }
                // What stops one language nearly always stops the next, and
                // each may take its whole time to do so.
                if !run.errors.is_empty() {
                    break;
                }
            }
        }
    }
    run.ran.elapsed_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    Report {
        status: if run.errors.is_empty() {
            Status::Ok
        } else {
            Status::Failed
        },
        frond,
        errors: run.errors,
        warnings: run.warnings,
        ran: run.ran,
    }
}

fn in_tongue(host: &FrondMockHost, tongue: Tongue<'_>) -> FrondWorkspaceSnapshot {
    FrondWorkspaceSnapshot {
        locale: tongue.tag.to_owned(),
        rtl: tongue.rtl,
        ..host.snapshot()
    }
}

#[derive(Default)]
struct Run {
    errors: Vec<Problem>,
    warnings: Vec<Problem>,
    ran: Ran,
}

impl Run {
    fn fail(&mut self, error: &FrondError, during: &str) {
        let problem = Problem::new(error, during);
        if !self.errors.contains(&problem) {
            self.errors.push(problem);
        }
    }

    /// A Frond with no words of its own at all has none to be missing.
    fn words(&mut self, bundle: &Bundle, tongues: &[Tongue<'_>]) {
        if bundle.locales.is_empty() {
            return;
        }
        let none = BTreeMap::new();
        let english = bundle.locales.get("en").unwrap_or(&none);
        for Tongue { tag, .. } in tongues {
            let Some(words) = bundle.locales.get(*tag) else {
                let message = format!("no words for {tag}; English is shown");
                self.warnings
                    .push(Problem::warning(LOCALE_MISSING, message, tag));
                continue;
            };
            let missing: BTreeSet<&str> = english
                .keys()
                .filter(|key| !words.contains_key(*key))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                let list: Vec<&str> = missing.into_iter().collect();
                let message = format!("missing: {}", list.join(", "));
                self.warnings
                    .push(Problem::warning(LOCALE_INCOMPLETE, message, tag));
            }
        }
    }

    fn render(&mut self, engine: &mut FrondEngine, during: &str) -> Option<FrondTree> {
        self.ran.renders += 1;
        match engine.render() {
            Ok((tree, TreeCounts { nodes, rows })) => {
                self.ran.nodes = self.ran.nodes.max(nodes);
                self.ran.rows = self.ran.rows.max(rows);
                Some(tree)
            }
            Err(error) => {
                self.fail(&error, during);
                None
            }
        }
    }

    /// Start it over `data`, and with `used`, use it and load it again.
    fn tried(&mut self, bundle: &Arc<Bundle>, data: FrondWorkspaceSnapshot, used: bool) {
        let data = Arc::new(data);
        let mut engine = match FrondEngine::start(bundle.clone(), data.clone(), Arc::default()) {
            Ok(engine) => engine,
            Err(error) => return self.fail(&error, "load"),
        };
        let Some(tree) = self.render(&mut engine, "render") else {
            return;
        };
        if !used || !self.used(&mut engine, tree) {
            return;
        }
        let carried = engine.carry();
        drop(engine);
        match FrondEngine::start_from(bundle.clone(), data, Arc::default(), carried) {
            Ok(mut engine) => {
                self.render(&mut engine, "reload");
            }
            Err(error) => self.fail(&error, "reload"),
        }
    }

    /// Press everything it shows, and everything it shows because of that.
    /// Whether the engine can go on.
    fn used(&mut self, engine: &mut FrondEngine, mut tree: FrondTree) -> bool {
        let mut done = HashSet::new();
        let mut waiting = Vec::new();
        for _ in 0..MOST_EVENTS {
            waiting.extend(asked_for(&tree, engine.take_commands()));
            let next = waiting.pop().or_else(|| {
                controls(&tree)
                    .into_iter()
                    .find(|event| !done.contains(event))
            });
            let Some(event) = next else {
                break;
            };
            let during = name_of(&event);
            done.insert(event.clone());
            self.ran.events += 1;
            if let Err(error) = engine.event(&event) {
                self.fail(&error, &during);
                if error.code.poisons_the_engine() {
                    return false;
                }
                continue;
            }
            match self.render(engine, &during) {
                Some(drawn) => tree = drawn,
                None => return false,
            }
        }
        true
    }
}

/// `click`, as a Frond's `event.type` has it.
fn name_of(event: &FrondEvent) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|json| Some(json.get("type")?.as_str()?.to_owned()))
        .unwrap_or_default()
}

fn editor(tree: &FrondTree) -> Option<String> {
    tree.slots()
        .find(|slot| slot.slot == SlotName::DocumentEditor)
        .map(|slot| slot.id.clone())
}

/// What Koru says back when it has done what was asked.
fn asked_for(tree: &FrondTree, commands: Vec<HostCommand>) -> Vec<FrondEvent> {
    let Some(slot_id) = editor(tree) else {
        return Vec::new();
    };
    commands
        .into_iter()
        .map(
            |HostCommand::OpenDocument(document_id)| FrondEvent::DocumentOpened {
                slot_id: slot_id.clone(),
                document_id,
                source: OpenedBy::Command,
            },
        )
        .collect()
}

/// One use of each control in `tree`.
fn controls(tree: &FrondTree) -> Vec<FrondEvent> {
    let mut out = Vec::new();
    for node in tree.nodes() {
        match node {
            Node::Button(button) if !button.disabled => out.push(FrondEvent::Click {
                id: button.id.clone(),
            }),
            Node::Input(input) => {
                for value in ["a", "no such page", ""] {
                    out.push(FrondEvent::Input {
                        id: input.id.clone(),
                        value: value.to_owned(),
                    });
                }
            }
            Node::VirtualList(list) => {
                for row in list.items.iter().take(ROWS_TRIED) {
                    if row.has_children {
                        out.push(FrondEvent::ToggleExpand {
                            id: list.id.clone(),
                            item_id: row.id.clone(),
                            expanded: !row.expanded,
                        });
                    }
                    out.push(FrondEvent::Select {
                        id: list.id.clone(),
                        item_id: row.id.clone(),
                    });
                }
            }
            Node::TabStrip(strip) => {
                let (id, document_id) = (strip.id.clone(), "page-1".to_owned());
                out.push(FrondEvent::TabSelected {
                    id: id.clone(),
                    document_id: document_id.clone(),
                });
                out.push(FrondEvent::TabClosed { id, document_id });
            }
            Node::HostSlot(slot) => {
                let source = match slot.slot {
                    SlotName::DocumentEditor => OpenedBy::EditorLink,
                    SlotName::TasksView => OpenedBy::TasksView,
                };
                out.extend(editor(tree).map(|slot_id| FrondEvent::DocumentOpened {
                    slot_id,
                    document_id: "page-2".to_owned(),
                    source,
                }));
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests;
