// SPDX-License-Identifier: MPL-2.0

//! The Agent's supervision adapter for the local MCP worker
//! (`koru-agent --worker mcp`). Shared startup composes it for both tray and
//! headless operation, and the Windows update path parks supervision before
//! stopping the child so it cannot respawn during image swap.

use std::io::Write;
use std::sync::OnceLock;
use std::time::Duration;

use koru_agent_worker::supervisor::{self, LaunchPlan, WorkerHandle, WorkerSpec};
use koru_mcp_server::relay_wire::{
    ClientHello, FRAME_VERSION, HANDSHAKE_TIMEOUT, PROTOCOL_VERSION, WorkerBootstrap,
    WorkerDoctorReport, WorkerGreeting,
};

use crate::Paths;

struct Child {
    bootstrap: WorkerBootstrap,
    endpoint: koru_ipc::Endpoint,
}

static MCP: OnceLock<WorkerHandle<Child>> = OnceLock::new();
static CONTROL_AUTHORITY: OnceLock<String> = OnceLock::new();
static BOTS_SERVICE_AUTHORITY: OnceLock<String> = OnceLock::new();

fn generate_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn control_authority() -> String {
    CONTROL_AUTHORITY.get_or_init(generate_secret).clone()
}

/// Per-Agent-lifetime private capability shared only between `gateway_worker`
/// and `mcp_worker` over their parent-to-child bootstrap pipes. Never sent to
/// stdio relay clients, providers, or public HTTP callers.
pub fn bots_service_authority() -> String {
    BOTS_SERVICE_AUTHORITY.get_or_init(generate_secret).clone()
}

/// Snapshot the supervised MCP worker's latest state and error, if started.
pub fn status() -> Option<koru_agent_worker::supervisor::StatusReport> {
    MCP.get().map(WorkerHandle::status)
}

pub fn start(paths: &Paths) -> Result<(), String> {
    let root = paths.root().to_path_buf();
    let root_isolated = paths.explicit_root().is_some();
    let segment = crate::segment().to_owned();
    let endpoint =
        koru_api_discovery::mcp_endpoint_at(&segment, &root).map_err(|error| error.to_string())?;
    let control = control_authority();
    let bots_authority = bots_service_authority();

    let mut spec = WorkerSpec::new(
        "mcp",
        move |_| {
            let bootstrap = WorkerBootstrap {
                launch_id: uuid::Uuid::new_v4(),
                segment: segment.clone(),
                root: root.clone(),
                control_authority: control.clone(),
                bots_service_authority: Some(bots_authority.clone()),
                root_isolated,
            };
            Ok(LaunchPlan {
                args: vec!["--root".into(), root.clone().into_os_string()],
                bootstrap: serde_json::to_vec(&bootstrap)
                    .map_err(|_| "failed to encode MCP worker bootstrap".to_owned())?,
                payload: Child {
                    bootstrap,
                    endpoint: endpoint.clone(),
                },
            })
        },
        |child: &Child| probe_control(child),
    );
    spec.ready_deadline = Duration::from_secs(30);
    spec.stop_deadline = Duration::from_secs(5);
    spec.health_interval = Duration::from_secs(30);
    spec.health = Some(Box::new(probe_control));
    spec.graceful_stop = Some(Box::new(|child| {
        match send_hello(
            &child.endpoint,
            &ClientHello::ControlStop {
                protocol_version: PROTOCOL_VERSION,
                authority: child.bootstrap.control_authority.clone(),
            },
        ) {
            Ok(WorkerGreeting::Stopping) => Ok(()),
            Ok(other) => Err(format!("unexpected MCP stop reply: {other:?}")),
            Err(error) => Err(error),
        }
    }));
    let _ = MCP.set(supervisor::start(spec));
    Ok(())
}

/// Normal quit stop (blocking, bounded by `stop_deadline`).
pub fn stop() {
    if let Some(handle) = MCP.get() {
        handle.stop();
    }
}

/// Park supervision BEFORE stopping the MCP worker child so it cannot respawn
/// during a Windows update image swap and releases its image lock, while
/// keeping supervision revivable via [`resume_after_abort`].
pub fn hold_and_stop_for_update() {
    if let Some(handle) = MCP.get() {
        handle.hold();
        let _ = handle.stop_serving();
    }
}

/// Restore MCP worker supervision after an aborted update.
pub fn resume_after_abort() {
    if let Some(handle) = MCP.get() {
        handle.resume();
    }
}

fn probe_control(child: &Child) -> Result<(), String> {
    match send_hello(
        &child.endpoint,
        &ClientHello::ControlHello {
            protocol_version: PROTOCOL_VERSION,
            authority: child.bootstrap.control_authority.clone(),
        },
    )? {
        WorkerGreeting::ControlReady { launch_id, .. }
            if launch_id == child.bootstrap.launch_id =>
        {
            Ok(())
        }
        WorkerGreeting::ControlReady { .. } => Err("mcp_worker launch_id mismatch".into()),
        WorkerGreeting::Refused { code, message, .. } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected MCP control reply: {other:?}")),
    }
}

/// Probe the supervised MCP worker's own boundary (never only the supervisor's
/// cached state). Never sends or exposes bootstrap secrets.
pub fn probe_doctor(paths: &Paths) -> Result<WorkerDoctorReport, String> {
    let endpoint = koru_api_discovery::mcp_endpoint_at(crate::segment(), paths.root())
        .map_err(|error| error.to_string())?;
    match send_hello(
        &endpoint,
        &ClientHello::Doctor {
            protocol_version: PROTOCOL_VERSION,
            segment: crate::segment().to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        },
    )? {
        WorkerGreeting::Doctor(report) => Ok(report),
        WorkerGreeting::Refused { code, message, .. } => Err(format!("{code}: {message}")),
        other => Err(format!("unexpected MCP doctor reply: {other:?}")),
    }
}

/// Human-readable status line for `koru-agent status`, probing the worker's
/// own boundary directly.
pub fn status_line(paths: &Paths) -> String {
    match probe_doctor(paths) {
        Ok(report) => format!(
            "  mcp:       serving (v{}, protocol v{}, gateway {}, bots {}, groups: {})",
            report.worker_version,
            report.protocol_version,
            report.gateway_status,
            report.bots_service_status,
            report.enabled_groups.join(",")
        ),
        Err(error) if error.contains("not running") || error.contains("not found") => {
            "  mcp:       not serving".into()
        }
        Err(error) => format!("  mcp:       unavailable ({error})"),
    }
}

fn send_hello(
    endpoint: &koru_ipc::Endpoint,
    hello: &ClientHello,
) -> Result<WorkerGreeting, String> {
    let mut stream = koru_ipc::connect_timed(endpoint, HANDSHAKE_TIMEOUT)
        .map_err(|error| format!("MCP worker not running: {error}"))?;
    let _ = koru_ipc::set_timeouts(&stream, Some(HANDSHAKE_TIMEOUT));
    let bytes = koru_ipc::frame::encode(FRAME_VERSION, hello).map_err(|error| error.to_string())?;
    stream
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    stream.flush().map_err(|error| error.to_string())?;
    let (version, greeting): (u8, WorkerGreeting) =
        koru_ipc::frame::read_frame(&mut stream).map_err(|error| error.to_string())?;
    if version != FRAME_VERSION {
        return Err(format!("unexpected MCP frame version {version}"));
    }
    Ok(greeting)
}

#[cfg(test)]
mod tests;
