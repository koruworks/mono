// SPDX-License-Identifier: MPL-2.0

//! One Frond's engine: QuickJS with a ceiling on its memory, a limit on each
//! call's time, and nothing of the machine in reach.
//!
//! A script gets the language's own built-ins and the `koru` object it is
//! handed. There is no `fetch`, no file, no timer and no `std`; an `import`
//! finds the Frond's own files, already in memory, or fails.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rquickjs::function::Func;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    CatchResultExt, CaughtError, Context, Ctx, Exception, Function, Module, Object, Persistent,
    Runtime, Value,
};

use crate::capabilities::Capability;
use crate::error::{Code, FrondError, Place};
use crate::event::{FrondEvent, HostCommand, MAX_COMMANDS};
use crate::host_data::{DocumentKind, FrondWorkspaceSnapshot};
use crate::source::Bundle;
use crate::tree::{FrondTree, TreeCounts};

/// How far one engine's memory may grow.
pub const MEMORY_LIMIT: usize = 128 * 1024 * 1024;
const STACK_LIMIT: usize = 512 * 1024;
/// How long loading and `init` may take together, and each later call.
pub const START_BUDGET: Duration = Duration::from_millis(1000);
pub const CALL_BUDGET: Duration = Duration::from_millis(500);

/// What the engine's native calls read. One per engine, on its thread.
struct HostState {
    bundle: Arc<Bundle>,
    data: Arc<FrondWorkspaceSnapshot>,
    /// Moves when `data` does, so a listing is only parsed again then.
    stamp: u32,
    /// A `render` is running, which may ask for nothing.
    rendering: bool,
    /// What the running call has asked for so far.
    commands: Vec<HostCommand>,
}

impl HostState {
    /// Ask for `id` to be shown. The empty word when it will be; otherwise
    /// why not, in the words an author reads.
    fn open_document(&mut self, id: String) -> Result<&'static str, Code> {
        if self.rendering {
            return Err(Code::CommandInRender);
        }
        if self.data.trashed.contains(&id) {
            return Ok("document_trashed");
        }
        match self.data.documents.iter().find(|row| row.id == id) {
            None => Ok("document_gone"),
            Some(row) if row.kind == DocumentKind::Folder => Ok("not_a_document"),
            Some(_) if self.commands.len() >= MAX_COMMANDS => Err(Code::TooManyCommands),
            Some(_) => {
                self.commands.push(HostCommand::OpenDocument(id));
                Ok("")
            }
        }
    }
}

/// What ends a call that has not ended itself.
#[derive(Clone)]
struct Watchdog {
    deadline: Rc<RefCell<Option<Instant>>>,
    /// Set by the owner to end whatever is running, now.
    cancel: Arc<AtomicBool>,
}

impl Watchdog {
    fn expired(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
            || self
                .deadline
                .borrow()
                .is_some_and(|at| Instant::now() >= at)
    }
}

// How often the engine has asked whether to go on: once in so many calls and
// turns of a loop, so it counts what a script did on any machine.
#[cfg(test)]
thread_local! {
    static WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The Frond's own functions and state, held between calls.
struct Script {
    koru: Persistent<Object<'static>>,
    on_event: Persistent<Function<'static>>,
    render: Persistent<Function<'static>>,
    stringify: Persistent<Function<'static>>,
    parse: Persistent<Function<'static>>,
    state: Persistent<Value<'static>>,
}

/// **Field order is drop order**: a value held past its runtime aborts the
/// process, so the script goes before the context, which holds the runtime.
pub struct FrondEngine {
    script: Option<Script>,
    context: Context,
    host: Rc<RefCell<HostState>>,
    watchdog: Watchdog,
}

struct BundleModules(Arc<Bundle>);

impl Resolver for BundleModules {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        beside(base, name)
            .filter(|path| self.0.scripts.contains_key(path))
            .ok_or_else(|| {
                Exception::throw_reference(
                    ctx,
                    &format!("import \"{name}\": this Frond has no such file"),
                )
            })
    }
}

impl Loader for BundleModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self
            .0
            .scripts
            .get(name)
            .ok_or_else(|| rquickjs::Error::new_loading(name))?;
        Module::declare(ctx.clone(), name, source.as_str())
    }
}

/// `name` as written in the file `base`, from the Frond's folder. `None` for a
/// bare name, and for one that climbs out.
fn beside(base: &str, name: &str) -> Option<String> {
    if !(name.starts_with("./") || name.starts_with("../")) {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

impl FrondEngine {
    /// Load a Frond and run its `init`. `cancel` ends whatever is running, from
    /// any thread.
    pub fn start(
        bundle: Arc<Bundle>,
        data: Arc<FrondWorkspaceSnapshot>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Self, FrondError> {
        Self::start_from(bundle, data, cancel, None)
    }

    /// The same, going on from `carried`, the state another load of this Frond
    /// was in ([`Self::carry`]). It is handed to `onReload`; a Frond without
    /// one, or whose `onReload` throws, starts from `init`.
    pub fn start_from(
        bundle: Arc<Bundle>,
        data: Arc<FrondWorkspaceSnapshot>,
        cancel: Arc<AtomicBool>,
        carried: Option<String>,
    ) -> Result<Self, FrondError> {
        let unavailable =
            |error: rquickjs::Error| FrondError::new(Code::EngineUnavailable, error.to_string());
        let runtime = Runtime::new().map_err(unavailable)?;
        runtime.set_memory_limit(MEMORY_LIMIT);
        runtime.set_max_stack_size(STACK_LIMIT);
        runtime.set_loader(BundleModules(bundle.clone()), BundleModules(bundle.clone()));
        let watchdog = Watchdog {
            deadline: Rc::default(),
            cancel,
        };
        let watching = watchdog.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || {
            #[cfg(test)]
            WORK.set(WORK.get() + 1);
            watching.expired()
        })));
        let context = Context::full(&runtime).map_err(unavailable)?;
        let mut engine = Self {
            script: None,
            context,
            host: Rc::new(RefCell::new(HostState {
                bundle,
                data,
                stamp: 0,
                rendering: false,
                commands: Vec::new(),
            })),
            watchdog,
        };
        let host = engine.host.clone();
        let script = engine.call(START_BUDGET, |ctx| load(ctx, &host, carried))?;
        engine.script = Some(script);
        Ok(engine)
    }

    /// The workspace changed. The Frond sees it the next time it asks.
    pub fn set_data(&mut self, data: Arc<FrondWorkspaceSnapshot>) {
        let mut host = self.host.borrow_mut();
        host.data = data;
        host.stamp = host.stamp.wrapping_add(1);
    }

    /// The state as JSON, for the next load of this Frond. `None` when it is
    /// not something JSON can say.
    pub fn carry(&self) -> Option<String> {
        let script = self.script.as_ref()?;
        let (state, stringify) = (script.state.clone(), script.stringify.clone());
        self.call(CALL_BUDGET, move |ctx| {
            stringify
                .restore(ctx)?
                .call::<_, Option<String>>((state.restore(ctx)?,))
        })
        .ok()
        .flatten()
    }

    /// What `init`, or the events since the last call, asked Koru to do.
    pub fn take_commands(&mut self) -> Vec<HostCommand> {
        std::mem::take(&mut self.host.borrow_mut().commands)
    }

    /// Run `onEvent`. One that fails changes nothing: neither the state nor
    /// what it had asked for.
    pub fn event(&mut self, event: &FrondEvent) -> Result<(), FrondError> {
        let asked = self.host.borrow().commands.len();
        let answer = self.run_event(event);
        if answer.is_err() {
            self.host.borrow_mut().commands.truncate(asked);
        }
        answer
    }

    fn run_event(&mut self, event: &FrondEvent) -> Result<(), FrondError> {
        let json = serde_json::to_string(event)
            .map_err(|error| FrondError::new(Code::ScriptThrew, error.to_string()))?;
        let Some(script) = self.script.as_ref() else {
            return Err(FrondError::new(Code::EngineUnavailable, ""));
        };
        let (state, koru, parse, on_event) = (
            script.state.clone(),
            script.koru.clone(),
            script.parse.clone(),
            script.on_event.clone(),
        );
        let next = self.call(CALL_BUDGET, move |ctx| {
            let state = state.restore(ctx)?;
            let event: Value = parse.restore(ctx)?.call((json,))?;
            let next: Value =
                on_event
                    .restore(ctx)?
                    .call((state.clone(), event, koru.restore(ctx)?))?;
            // Nothing returned means the state was changed in place.
            let next = if next.is_undefined() { state } else { next };
            Ok(Persistent::save(ctx, next))
        })?;
        if let Some(script) = self.script.as_mut() {
            script.state = next;
        }
        Ok(())
    }

    pub fn render(&mut self) -> Result<(FrondTree, TreeCounts), FrondError> {
        let Some(script) = self.script.as_ref() else {
            return Err(FrondError::new(Code::EngineUnavailable, ""));
        };
        let (state, koru, stringify, render) = (
            script.state.clone(),
            script.koru.clone(),
            script.stringify.clone(),
            script.render.clone(),
        );
        self.host.borrow_mut().rendering = true;
        let json = self.call(CALL_BUDGET, move |ctx| {
            let tree: Value = render
                .restore(ctx)?
                .call((state.restore(ctx)?, koru.restore(ctx)?))?;
            let json: Value = stringify.restore(ctx)?.call((tree,))?;
            Ok(json
                .into_string()
                .map(|json| json.to_string())
                .transpose()?
                .unwrap_or_else(|| "null".to_owned()))
        });
        self.host.borrow_mut().rendering = false;
        let (tree, counts) = FrondTree::parse(&json?)?;
        let host = self.host.borrow();
        for slot in tree.slots() {
            host.bundle.manifest.granted.require(slot.capability())?;
        }
        Ok((tree, counts))
    }

    /// Run `work` against the clock, and say what went wrong in our words.
    fn call<T>(
        &self,
        budget: Duration,
        work: impl for<'js> FnOnce(&Ctx<'js>) -> rquickjs::Result<T>,
    ) -> Result<T, FrondError> {
        *self.watchdog.deadline.borrow_mut() = Some(Instant::now() + budget);
        let answer = self.context.with(|ctx| {
            let answer = work(&ctx).catch(&ctx).map_err(|error| self.explain(error));
            // Promises a call left behind settle inside its own time, and what
            // one of them throws has no caller to be thrown at.
            if answer.is_ok() && ctx.drain_jobs().is_err() && self.watchdog.expired() {
                return Err(FrondError::new(Code::TimedOut, ""));
            }
            answer
        });
        *self.watchdog.deadline.borrow_mut() = None;
        answer
    }

    fn explain(&self, error: CaughtError<'_>) -> FrondError {
        // The clock first: what it interrupts surfaces as an ordinary error.
        if self.watchdog.expired() {
            return FrondError::new(Code::TimedOut, "");
        }
        let (message, stack, name) = match &error {
            CaughtError::Exception(thrown) => (
                thrown.message().unwrap_or_default(),
                thrown.stack().unwrap_or_default(),
                thrown
                    .as_object()
                    .get::<_, String>("name")
                    .unwrap_or_default(),
            ),
            CaughtError::Value(value) => (
                value
                    .as_string()
                    .and_then(|said| said.to_string().ok())
                    // With no memory left there is none to say so in.
                    .unwrap_or_else(|| {
                        if value.is_null() {
                            "out of memory".to_owned()
                        } else {
                            String::new()
                        }
                    }),
                String::new(),
                String::new(),
            ),
            CaughtError::Error(error) => (error.to_string(), String::new(), String::new()),
        };
        let at = place_in(&stack, &self.host.borrow().bundle.scripts);
        let (code, detail) = if message == "out of memory" {
            (Code::OutOfMemory, String::new())
        } else if let Some(capability) = message.strip_prefix("capability_not_declared:") {
            (Code::CapabilityNotDeclared, capability.to_owned())
        } else if let Some(code) = [Code::CommandInRender, Code::TooManyCommands]
            .into_iter()
            .find(|code| message == code.as_str())
        {
            (code, "openDocument".to_owned())
        } else if let Some(export) = message.strip_prefix("export_missing:") {
            (Code::ExportMissing, export.to_owned())
        } else if name == "SyntaxError" || message.starts_with("import \"") {
            (Code::ScriptInvalid, message)
        } else {
            (Code::ScriptThrew, message)
        };
        FrondError::new(code, detail).at(at)
    }
}

/// The first place in `stack` that is one of the Frond's own files.
fn place_in(stack: &str, scripts: &BTreeMap<String, String>) -> Option<Place> {
    stack.lines().find_map(|line| {
        // `    at render (frond.js:12:5)`, or `    at frond.js:12:5`.
        let line = line.trim().trim_end_matches(')');
        let from = line.rfind(['(', ' ']).map_or(0, |at| at + 1);
        let mut parts = line[from..].rsplitn(3, ':');
        let column = parts.next()?.parse().ok()?;
        let line = parts.next()?.parse().ok()?;
        let file = parts.next()?;
        scripts.contains_key(file).then(|| Place {
            file: file.to_owned(),
            line,
            column,
        })
    })
}

/// Evaluate the Frond's entry, hand it `koru`, and run `init`, or `onReload`
/// where there is a state to go on from.
fn load<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<RefCell<HostState>>,
    carried: Option<String>,
) -> rquickjs::Result<Script> {
    // Taken before the Frond's own code runs, as the SDK takes its own.
    let json: Object = ctx.globals().get("JSON")?;
    let parse: Function = json.get("parse")?;
    let stringify: Function = json.get("stringify")?;
    let koru: Object = ctx
        .eval::<Function, _>(include_str!("sdk.js"))?
        .call((native(ctx, host)?,))?;

    let (entry, source) = {
        let host = host.borrow();
        let entry = host.bundle.manifest.entry.clone();
        let source = host.bundle.scripts.get(&entry).cloned().unwrap_or_default();
        (entry, source)
    };
    let (module, done) = Module::declare(ctx.clone(), entry, source)?.eval()?;
    done.finish::<()>()?;
    let export = |name: &str| -> rquickjs::Result<Function<'js>> {
        module
            .get::<_, Value>(name)
            .ok()
            .and_then(Value::into_function)
            .ok_or_else(|| Exception::throw_type(ctx, &format!("export_missing:{name}")))
    };
    let init = export("init")?;
    let on_event = export("onEvent")?;
    let render = export("render")?;
    let on_reload = module
        .get::<_, Value>("onReload")
        .ok()
        .and_then(Value::into_function);
    let gone_on = match (on_reload, carried) {
        (Some(on_reload), Some(carried)) => go_on(ctx, host, &on_reload, &parse, &koru, carried),
        _ => None,
    };
    let state: Value = match gone_on {
        Some(state) => state,
        None => init.call((koru.clone(),))?,
    };
    Ok(Script {
        koru: Persistent::save(ctx, koru),
        on_event: Persistent::save(ctx, on_event),
        render: Persistent::save(ctx, render),
        stringify: Persistent::save(ctx, stringify),
        parse: Persistent::save(ctx, parse),
        state: Persistent::save(ctx, state),
    })
}

/// The state `onReload` makes of the one before, or `None` if it throws. What
/// it had asked for by then is dropped with it. One that ran out of time has
/// used up `init`'s as well, which is how that is reported.
fn go_on<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<RefCell<HostState>>,
    on_reload: &Function<'js>,
    parse: &Function<'js>,
    koru: &Object<'js>,
    carried: String,
) -> Option<Value<'js>> {
    let answer = parse.call((carried,)).and_then(|before: Value| {
        let next: Value = on_reload.call((before.clone(), koru.clone()))?;
        // As for `onEvent`: nothing returned is the same state, changed or not.
        Ok(if next.is_undefined() { before } else { next })
    });
    answer
        .inspect_err(|_| {
            let _ = ctx.catch();
            host.borrow_mut().commands.clear();
        })
        .ok()
}

/// The native calls behind `koru`. Each checks its own capability, so there is
/// no second way in that forgets to.
fn native<'js>(ctx: &Ctx<'js>, host: &Rc<RefCell<HostState>>) -> rquickjs::Result<Object<'js>> {
    fn need(ctx: &Ctx<'_>, host: &HostState, capability: Capability) -> rquickjs::Result<()> {
        host.bundle
            .manifest
            .granted
            .require(capability)
            .map_err(|refused| {
                Exception::throw_type(
                    ctx,
                    &format!("{}:{}", refused.code.as_str(), refused.detail),
                )
            })
    }
    fn json(ctx: &Ctx<'_>, value: &impl serde::Serialize) -> rquickjs::Result<String> {
        serde_json::to_string(value)
            .map_err(|error| Exception::throw_internal(ctx, &error.to_string()))
    }

    let out = Object::new(ctx.clone())?;
    let at = host.clone();
    out.set("stamp", Func::from(move || at.borrow().stamp))?;
    let at = host.clone();
    out.set(
        "workspace",
        Func::from(move |ctx: Ctx<'_>| -> rquickjs::Result<String> {
            let host = at.borrow();
            need(&ctx, &host, Capability::WorkspaceRead)?;
            json(&ctx, &host.data.workspace)
        }),
    )?;
    let at = host.clone();
    out.set(
        "documents",
        Func::from(move |ctx: Ctx<'_>| -> rquickjs::Result<String> {
            let host = at.borrow();
            need(&ctx, &host, Capability::DocsRead)?;
            json(&ctx, &host.data.documents)
        }),
    )?;
    let at = host.clone();
    out.set(
        "requireDocuments",
        Func::from(move |ctx: Ctx<'_>| need(&ctx, &at.borrow(), Capability::DocsRead)),
    )?;
    let at = host.clone();
    out.set(
        "openDocument",
        Func::from(
            move |ctx: Ctx<'_>, id: String| -> rquickjs::Result<&'static str> {
                need(&ctx, &at.borrow(), Capability::HostDocumentEditor)?;
                at.borrow_mut()
                    .open_document(id)
                    .map_err(|refused| Exception::throw_type(&ctx, refused.as_str()))
            },
        ),
    )?;
    let at = host.clone();
    out.set(
        "locale",
        Func::from(move || at.borrow().data.locale.clone()),
    )?;
    let at = host.clone();
    out.set("rtl", Func::from(move || at.borrow().data.rtl))?;
    let at = host.clone();
    out.set(
        "word",
        // A missing word reads as its key: seen at once, and never blank.
        Func::from(move |key: String| {
            let host = at.borrow();
            host.bundle
                .word(&host.data.locale, &key)
                .map_or(key.clone(), str::to_owned)
        }),
    )?;
    let at = host.clone();
    out.set(
        "hostLabel",
        Func::from(move |token: String| {
            at.borrow()
                .data
                .host_labels
                .iter()
                .find(|(name, _)| *name == token)
                .map_or(token.clone(), |(_, label)| label.clone())
        }),
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests;
