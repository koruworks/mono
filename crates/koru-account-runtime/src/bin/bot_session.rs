// SPDX-License-Identifier: MPL-2.0
//! Native Pool-mode Cloud Bots carrier and resident operator. Account
//! operations run only in the existing Agent for this installation; no account
//! credentials leave Agent.

#[path = "bot_session/carrier.rs"]
mod carrier;
#[path = "bot_session/protocol.rs"]
mod protocol;
#[path = "bot_session/route.rs"]
mod route;
#[path = "bot_session/routines.rs"]
mod routines;
#[path = "bot_session/seat.rs"]
mod seat;
#[path = "bot_session/tools.rs"]
mod tools;

use koru_agent_wire::{
    AccountCommand, AccountOperationResult, AccountStage, AgentGreeting, BotSessionIntent,
    BotSessionOutcome, FRAME_VERSION, FromAgent, FromShell, PROTOCOL_VERSION, Push, Request,
    Response, ShellHello,
};
use koru_ipc::{Endpoint, frame};
use koru_network_iroh::bot_session::Dialer;
use std::{
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

/// The question Koru asks before it starts this helper for anything else.
/// The answer is the Agent protocol the helper speaks, as one decimal line.
/// Koru, its Agent and this helper are installed together and speak one
/// protocol; a helper from before protocol 58 does not know the question and
/// exits non-zero having printed nothing, which is how Koru tells that one
/// of them was replaced while it ran.
const PROTOCOL_VERSION_QUERY: &str = "--protocol-version";

fn protocol_version_answer(args: &[String]) -> Option<String> {
    matches!(args, [query] if query == PROTOCOL_VERSION_QUERY).then(|| PROTOCOL_VERSION.to_string())
}

/// The Agent of this installation speaks another protocol than this helper.
#[derive(Debug)]
struct IncompatibleAgent {
    /// The protocol the Agent speaks.
    agent: u32,
}

impl std::fmt::Display for IncompatibleAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the Agent speaks protocol {} and this helper speaks {PROTOCOL_VERSION}",
            self.agent
        )
    }
}

impl std::error::Error for IncompatibleAgent {}

fn incompatible(agent: u32) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, IncompatibleAgent { agent })
}

/// The one line this helper prints when the Agent turned it away for its
/// protocol: `{"error":"incompatible_helper","expected":57,"actual":58}`,
/// where `expected` is what the Agent speaks and `actual` what this helper
/// does. The shape is fixed, key order included: whoever started the helper
/// reads it, and a program that does not know it treats it as a failed start.
fn incompatible_helper_line(error: &io::Error) -> Option<String> {
    let agent = error.get_ref()?.downcast_ref::<IncompatibleAgent>()?.agent;
    Some(format!(
        "{{\"error\":\"incompatible_helper\",\"expected\":{agent},\"actual\":{PROTOCOL_VERSION}}}"
    ))
}

/// Whether `line` is [`incompatible_helper_line`]'s, to the byte. `prepare`
/// passes on that one line of what the host it started said, and no other.
fn is_incompatible_helper_line(line: &str) -> bool {
    let number = |digits: &str| digits.parse::<u32>().is_ok_and(|n| n.to_string() == digits);
    line.strip_prefix(r#"{"error":"incompatible_helper","expected":"#)
        .and_then(|rest| rest.strip_suffix('}'))
        .and_then(|rest| rest.split_once(r#","actual":"#))
        .is_some_and(|(expected, actual)| number(expected) && number(actual))
}

/// A session open the account service answered with a reason.
#[derive(Debug)]
struct SessionRefused {
    /// The reason, as the Agent's wire names it.
    code: &'static str,
}

impl std::fmt::Display for SessionRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the session was not admitted: {}", self.code)
    }
}

impl std::error::Error for SessionRefused {}

/// Which of the two answers that mean "this Pod is not running now" a failed
/// session open carried, if either: `sleeping` or `waking`.
///
/// Nothing here wakes a Pod, so asking again changes nothing and spends one
/// of the few session opens an account has. A host that reads this stops
/// attaching and says which answer it got.
pub(crate) fn pod_resting(error: &io::Error) -> Option<&'static str> {
    let refused = error.get_ref()?.downcast_ref::<SessionRefused>()?;
    matches!(refused.code, "sleeping" | "waking").then_some(refused.code)
}

/// Which of the two answers that mean "this Pod has not verified the Bot's
/// agent" a failed session open carried, if either: `capability_unverified`
/// or `executable_unverified`.
///
/// The Pod says this before anything of the Bot's is sent to it. A host
/// moving a Bot for the first time says which it got, so the person reads a
/// reason and not a failure to connect.
pub(crate) fn agent_unverified(error: &io::Error) -> Option<&'static str> {
    let refused = error.get_ref()?.downcast_ref::<SessionRefused>()?;
    matches!(
        refused.code,
        "capability_unverified" | "executable_unverified"
    )
    .then_some(refused.code)
}

/// The request and the peer of an admitted session. Every other answer to a
/// session open is a reason, and leaves this helper nothing to dial; the
/// error names the reason.
fn admitted(result: AccountOperationResult) -> io::Result<(String, String)> {
    match result {
        AccountOperationResult::BotSession {
            request,
            outcome: BotSessionOutcome::Admitted { peer },
        } => Ok((request, peer)),
        AccountOperationResult::BotSession { outcome, .. } => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            SessionRefused {
                code: outcome.code(),
            },
        )),
        _ => Err(denied()),
    }
}

/// A Pod as `pods` prints it: every value the Agent reported, one JSON object
/// to a line, under the names of the Agent's wire.
fn pod_line(pod: &koru_agent_wire::BotPod) -> io::Result<String> {
    Ok(serde_json::to_string(pod)?)
}

fn receive<T: serde::de::DeserializeOwned>(r: &mut impl Read) -> io::Result<T> {
    let (version, value) = frame::read_frame(r)?;
    if version != FRAME_VERSION {
        return Err(denied());
    }
    Ok(value)
}

pub(crate) enum Operation {
    List {
        expected: (u64, String),
        after: Option<String>,
    },
    Connect {
        intent: BotSessionIntent,
        desktop: bool,
        selector: String,
        client: String,
        pod_id: Option<String>,
    },
}

fn exchange(
    mut r: impl Read,
    mut w: impl Write,
    operation: Operation,
) -> io::Result<AccountOperationResult> {
    let send = |w: &mut dyn Write, command, expected_owner_scope, id| {
        frame::write_frame(
            &mut &mut *w,
            FRAME_VERSION,
            &FromShell::Request {
                id,
                body: Request::Account {
                    command,
                    expected_owner_scope,
                },
            },
        )?;
        w.flush()
    };
    frame::write_frame(
        &mut w,
        FRAME_VERSION,
        &ShellHello {
            product: "koru-bot-session".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
        },
    )?;
    w.flush()?;
    let welcome = match receive(&mut r)? {
        AgentGreeting::Welcome(welcome) => welcome,
        // An Agent that speaks another protocol says which. Nothing else
        // has been asked of it yet, so nothing is half done.
        AgentGreeting::Refused { what, ours, .. }
            if what == "protocol" && ours != PROTOCOL_VERSION =>
        {
            return Err(incompatible(ours));
        }
        AgentGreeting::Refused { .. } => return Err(denied()),
    };
    if welcome.protocol_version != PROTOCOL_VERSION {
        return Err(incompatible(welcome.protocol_version));
    }
    send(&mut w, AccountCommand::Status, None, 1)?;
    let mut current: Option<(u64, String)> = None;
    let mut generation = None;
    let mut answer = None;
    // The listing asked before a session is opened, to learn which protocol
    // the Pod being opened speaks: its generation, and the pages read. That
    // Pod is the one the caller named, or else the one that hosts the Bot
    // the selector is for.
    //
    // A Bot no Pod hosts yet is on its first move, and the service picks the
    // Pod. There is then no one Pod to ask about, so the answer is taken from
    // all of them: when every Pod of the account speaks protocol 4, whichever
    // one the service picks does. `unplaced` holds that, over the pages read:
    // whether a Pod was listed, and whether every one listed speaks it.
    let mut probe = None;
    let mut pages = 0u8;
    let mut unplaced = (false, true);
    let hosted = match &operation {
        Operation::Connect {
            pod_id: None,
            selector,
            ..
        } => match protocol::parse_request(selector) {
            Ok(protocol::ParsedRequest::Move(parsed)) => {
                uuid::Uuid::parse_str(&parsed.info.bot).ok()
            }
            _ => None,
        },
        _ => None,
    };
    // The session open. `protocol` is 4 only for a Pod whose listing says it
    // speaks protocol 4, and for a first move of an account whose Pods all
    // do. A protocol 3 Pod, a listing with no version, a named Pod the
    // listing does not hold, a first move of an account with any other Pod
    // and an open with no Bot named all send the request every service
    // already answers, byte for byte. Nothing here wakes a Pod or claims a
    // chat.
    //
    // The first move matters because the older request cannot name every
    // agent: the service answers it as it always did, for the agents it
    // always knew, and turns away one that runs only on a protocol 4 Pod.
    let open = |account: &str, protocol: Option<u32>| match &operation {
        Operation::Connect {
            intent,
            desktop,
            selector,
            client,
            pod_id,
        } => Ok(AccountCommand::OpenBotSession {
            account: account.to_owned(),
            intent: *intent,
            desktop: *desktop,
            selector: selector.clone(),
            client: client.clone(),
            pod_id: pod_id.clone(),
            protocol,
            wake: false,
            wake_reason: None,
            chat_claim_id: None,
        }),
        Operation::List { .. } => Err(denied()),
    };
    for _ in 0..128 {
        match receive::<FromAgent>(&mut r)? {
            FromAgent::Response {
                id: 1,
                body: Response::Account { state },
            } if current.is_none() && state.stage == AccountStage::SignedIn => {
                let account = state.active_account_id.ok_or_else(denied)?;
                current = Some((state.active_scope, account.clone()));
                let (command, id) = match &operation {
                    Operation::List { expected, after } if Some(expected) == current.as_ref() => (
                        AccountCommand::ListBotPods {
                            account,
                            after: after.clone(),
                        },
                        2,
                    ),
                    // The listing is a read. It costs no session open.
                    Operation::Connect { pod_id, .. } if pod_id.is_some() || hosted.is_some() => (
                        AccountCommand::ListBotPods {
                            account,
                            after: None,
                        },
                        4,
                    ),
                    Operation::Connect { .. } => (open(&account, None)?, 2),
                    _ => return Err(denied()),
                };
                send(&mut w, command, Some(state.active_scope), id)?;
            }
            FromAgent::Response {
                id: 4,
                body:
                    Response::AccountQueued {
                        owner_scope,
                        generation: g,
                    },
            } if current.as_ref().map(|v| v.0) == Some(owner_scope)
                && probe.is_none()
                && generation.is_none() =>
            {
                probe = Some(g);
            }
            FromAgent::Push {
                body:
                    Push::AccountResult {
                        owner_scope,
                        generation: g,
                        result,
                    },
            } if probe == Some(g) && current.as_ref().map(|v| v.0) == Some(owner_scope) => {
                probe = None;
                let (scope, account) = current.clone().ok_or_else(denied)?;
                let Operation::Connect { pod_id: named, .. } = &operation else {
                    return Err(denied());
                };
                // A listing that failed says nothing about the Pod, and
                // nothing about the Pods of the account either.
                let pods = match result {
                    AccountOperationResult::BotPods { pods } => pods,
                    _ => {
                        unplaced.1 = false;
                        Vec::new()
                    }
                };
                unplaced.0 |= !pods.is_empty();
                unplaced.1 &= pods.iter().all(|pod| pod.protocol_version == Some(4));
                let found = pods.iter().find(|pod| match named {
                    Some(id) => &pod.id == id,
                    None => pod
                        .bots
                        .iter()
                        .any(|bot| hosted.is_some() && uuid::Uuid::parse_str(bot).ok() == hosted),
                });
                let (command, id) = match (found, pods.last()) {
                    (Some(pod), _) => (
                        open(
                            &account,
                            pod.protocol_version.filter(|version| *version == 4),
                        )?,
                        2,
                    ),
                    (None, Some(last)) if pods.len() >= 64 && pages < 8 => {
                        pages += 1;
                        (
                            AccountCommand::ListBotPods {
                                account,
                                after: Some(last.id.clone()),
                            },
                            4,
                        )
                    }
                    (None, last) => {
                        // Every page was read (the last one was not full),
                        // no Pod was named, and none hosts the Bot.
                        let every_pod_speaks_4 = named.is_none()
                            && last.is_none_or(|_| pods.len() < 64)
                            && unplaced == (true, true);
                        (open(&account, every_pod_speaks_4.then_some(4))?, 2)
                    }
                };
                send(&mut w, command, Some(scope), id)?;
            }
            FromAgent::Response {
                id: 2,
                body:
                    Response::AccountQueued {
                        owner_scope,
                        generation: g,
                    },
            } if current.as_ref().map(|v| v.0) == Some(owner_scope) && generation.is_none() => {
                generation = Some(g);
            }
            FromAgent::Push {
                body:
                    Push::AccountResult {
                        owner_scope,
                        generation: g,
                        result,
                    },
            } if generation == Some(g)
                && current.as_ref().map(|v| v.0) == Some(owner_scope)
                && answer.is_none() =>
            {
                if !matches!(
                    (&operation, &result),
                    (
                        Operation::List { .. },
                        AccountOperationResult::BotPods { .. }
                    ) | (
                        Operation::Connect { .. },
                        AccountOperationResult::BotSession { .. }
                    )
                ) {
                    return Err(denied());
                }
                answer = Some(result);
                send(&mut w, AccountCommand::Status, None, 3)?;
            }
            FromAgent::Response {
                id: 3,
                body: Response::Account { state },
            } if state.stage == AccountStage::SignedIn
                && current
                    == Some((
                        state.active_scope,
                        state.active_account_id.clone().ok_or_else(denied)?,
                    )) =>
            {
                return answer.ok_or_else(denied);
            }
            FromAgent::Push {
                body: Push::AccountResult { .. },
            }
            | FromAgent::Response { .. } => return Err(denied()),
            _ => {}
        }
    }
    Err(denied())
}

fn resolve_root_from(
    env_root: Option<String>,
    channel_root: Option<PathBuf>,
) -> io::Result<PathBuf> {
    match env_root {
        Some(root) => {
            let path = PathBuf::from(root);
            if !path.is_absolute() {
                return Err(denied());
            }
            Ok(path)
        }
        None => channel_root.ok_or_else(denied),
    }
}

fn agent_endpoint_from(env_root: Option<String>, segment: &str) -> io::Result<Endpoint> {
    match env_root {
        Some(root) => {
            let path = Path::new(&root);
            if !path.is_absolute() {
                return Err(denied());
            }
            Endpoint::for_service_channel_root(koru_ipc::AGENT, segment, path).map_err(|_| denied())
        }
        None => Endpoint::for_service(koru_ipc::AGENT, segment).map_err(|_| denied()),
    }
}

fn resolve_root() -> io::Result<PathBuf> {
    resolve_root_from(
        koru_env::value(koru_env::name::KORU_ROOT),
        koru_channel::channel_root(),
    )
}

fn agent_endpoint() -> io::Result<Endpoint> {
    agent_endpoint_from(
        koru_env::value(koru_env::name::KORU_ROOT),
        koru_channel::segment(),
    )
}

pub(crate) fn authorize(operation: Operation) -> io::Result<AccountOperationResult> {
    let ep = agent_endpoint()?;
    let stream = koru_ipc::connect(&ep).map_err(|_| denied())?;
    koru_ipc::set_timeouts(&stream, Some(Duration::from_secs(15)));
    exchange(&stream, &stream, operation).inspect_err(|error| {
        // Said once: a resident host asks the Agent again on every reconnect.
        static SAID: std::sync::Once = std::sync::Once::new();
        if let Some(line) = incompatible_helper_line(error) {
            SAID.call_once(|| emit_status_line(&line));
        }
    })
}

fn emit_status_line(event: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{event}");
    let _ = out.flush();
}

async fn run() -> u8 {
    let args = std::env::args().skip(1).collect::<Vec<_>>();

    if let Some(answer) = protocol_version_answer(&args) {
        emit_status_line(&answer);
        return 0;
    }

    if let [action, provider] = args.as_slice()
        && action == "move-tools"
    {
        let json = tools::inventory_json(provider);
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{json}");
        let _ = out.flush();
        return 0;
    }

    if let [action, selector] = args.as_slice()
        && action == "prepare"
    {
        let Ok(root) = resolve_root() else {
            return 2;
        };
        let state_dir = koru_agent_accounts::cloud_routes::state_dir(&root);
        let Ok(self_exe) = std::env::current_exe() else {
            return 2;
        };
        return route::run_prepare(&root, &state_dir, &self_exe, selector, emit_status_line);
    }

    if let [action, selector] = args.as_slice()
        && action == "host"
    {
        let Ok(protocol::ParsedRequest::Move(parsed)) = protocol::parse_request(selector) else {
            return 2;
        };
        // `prepare` refuses the same before it starts this.
        if !parsed.starts_on_its_route() {
            return 2;
        }
        let Ok(root) = resolve_root() else {
            return 2;
        };
        let state_dir = koru_agent_accounts::cloud_routes::state_dir(&root);
        let Ok(exe) = std::env::current_exe() else {
            return 2;
        };
        let Some(exe_dir) = exe.parent().map(Path::to_path_buf) else {
            return 2;
        };
        return route::run_host(root, state_dir, exe_dir, parsed, false, emit_status_line).await;
    }

    if let [action, bot_hex] = args.as_slice()
        && action == "rejoin-pool"
    {
        let Ok(root) = resolve_root() else {
            return 2;
        };
        let state_dir = koru_agent_accounts::cloud_routes::state_dir(&root);
        let Ok(exe) = std::env::current_exe() else {
            return 2;
        };
        let Some(exe_dir) = exe.parent().map(Path::to_path_buf) else {
            return 2;
        };
        return route::run_rejoin_pool(root, state_dir, exe_dir, bot_hex, emit_status_line).await;
    }

    match run_carrier_subcommand(&args).await {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

async fn run_carrier_subcommand(args: &[String]) -> io::Result<()> {
    if let [action, scope, account] = args
        && action == "pods"
    {
        let expected = (scope.parse().map_err(|_| denied())?, account.clone());
        let mut after = None;
        loop {
            let AccountOperationResult::BotPods { pods } = authorize(Operation::List {
                expected: expected.clone(),
                after: after.clone(),
            })?
            else {
                return Err(denied());
            };
            if pods.len() > 64 {
                return Err(denied());
            }
            for pod in &pods {
                if after.as_ref().is_some_and(|last| last >= &pod.id) {
                    return Err(denied());
                }
                after = Some(pod.id.clone());
                println!("{}", pod_line(pod)?);
            }
            if pods.len() < 64 {
                return Ok(());
            }
        }
    }
    let (intent, mode, selector, pod_id) = match args {
        [intent, mode, selector] => (intent, mode, selector, None),
        [intent, mode, selector, pod]
            if intent == "login"
                && uuid::Uuid::parse_str(pod)
                    .is_ok_and(|id| !id.is_nil() && id.to_string() == *pod) =>
        {
            (intent, mode, selector, Some(pod.clone()))
        }
        _ => return Err(denied()),
    };
    let desktop = match mode.as_str() {
        "resident" => true,
        "light" => false,
        _ => return Err(denied()),
    };
    let intent = match intent.as_str() {
        "login" => BotSessionIntent::Login,
        "offer" => BotSessionIntent::Offer,
        "rejoin" => BotSessionIntent::Rejoin,
        _ => return Err(denied()),
    };
    let d = Dialer::new(koru_network_iroh::PRODUCTION_RELAY_URL).await?;
    let key = d.public_key();
    let input = selector.clone();
    let (request, peer) = admitted(
        tokio::time::timeout(
            Duration::from_secs(30),
            tokio::task::spawn_blocking(move || {
                authorize(Operation::Connect {
                    intent,
                    desktop,
                    selector: input,
                    client: key,
                    pod_id,
                })
            }),
        )
        .await
        .map_err(|_| denied())?
        .map_err(|_| denied())??,
    )?;
    let link = d.connect(&peer, &request, desktop, selector).await?;
    if intent == BotSessionIntent::Login {
        let (pipe, out) = tokio::io::duplex(16384);
        let forward = link.sign_in(
            pipe,
            matches!(
                selector.split('.').nth(3),
                Some("claude" | "antigravity" | "opencode")
            )
            .then(tokio::io::stdin),
        );
        let report = async {
            let mut input = tokio::io::BufReader::new(out.take(32769));
            let mut output = tokio::io::stdout();
            let mut line = String::new();
            let mut verified = false;
            while input.read_line(&mut line).await? > 0 {
                if verified || line.len() > 8192 || !line.ends_with('\n') {
                    return Err(denied());
                }
                if line == "KORU_SIGNED_IN\n" {
                    verified = true;
                } else if line.starts_with("KORU_LINK ")
                    || line.starts_with("KORU_DEVICE ")
                    || (line == "KORU_KEY_REQUIRED\n"
                        && selector.split('.').nth(3) == Some("opencode"))
                {
                    output.write_all(line.as_bytes()).await?;
                    output.flush().await?;
                } else {
                    return Err(denied());
                }
                line.clear();
            }
            if !verified {
                return Err(denied());
            }
            Ok(())
        };
        tokio::try_join!(forward, report)?;
        Ok(())
    } else {
        link.forward(tokio::io::stdin(), tokio::io::stdout()).await
    }
}

/// Prevent child processes spawned by `koru-bot-session` (detached `host`,
/// MCP tool servers, desktop viewer) from inheriting this process's piped
/// standard handles on Windows. Otherwise a long-lived child holds the write
/// end of `koru.exe`'s progress pipe open after `prepare` exits, stalling
/// `cloud_setup.rs` until its 340s timeout.
#[cfg(windows)]
pub(crate) fn clear_std_handle_inheritance() {
    use windows_sys::Win32::Foundation::{
        HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    for std_id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: Querying and clearing inheritance on our own standard
        // handles only; null and invalid handles are skipped.
        unsafe {
            let handle = GetStdHandle(std_id);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn clear_std_handle_inheritance() {}

fn main() -> std::process::ExitCode {
    clear_std_handle_inheritance();
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return std::process::ExitCode::from(2);
    };
    let code = runtime.block_on(run());
    // A console pipe read cannot be cancelled on every Windows build.
    runtime.shutdown_background();
    std::process::ExitCode::from(code)
}

#[cfg(test)]
#[path = "bot_session/tests.rs"]
mod tests;
