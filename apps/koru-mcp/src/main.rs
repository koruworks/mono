// SPDX-License-Identifier: MPL-2.0

//! `koru-mcp` — a quiet, complete stdio MCP relay suitable for ChatGPT, Codex
//! and Claude.
//!
//! During `serve`, stdout belongs exclusively to MCP JSON-RPC framing. All tool
//! execution, session isolation, backend reconnection, and loopback image
//! uploads live in the supervised `koru-agent --worker mcp` process. Diagnostics
//! go to stderr and the rotating log file; `doctor` is a separate invocation
//! that probes the worker's own boundary and prints JSON.

mod relay;

use std::path::PathBuf;

use koru_mcp_server::{
    MODEL_RESOURCE_URI, Toolsets,
    relay_wire::{INIT_RETRY_INTERVAL, MAX_INIT_WAIT},
};
use relay::{IpcRelayConnector, RelayConfig, RelayConnector, run_stdio_relay};
use tokio::io::BufReader;

const LOG_FILTER: &str = "warn,koru_mcp=info,koru_mcp_server=info";

fn main() {
    if let Err(error) = run() {
        eprintln!("koru-mcp: {error}");
        std::process::exit(1);
    }
}

fn init_logging(root: &std::path::Path) -> koru_log::Logging {
    koru_log::init_file_and_stderr(root, "koru-mcp.log", LOG_FILTER)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let options = parse_args(std::env::args().skip(1)).map_err(std::io::Error::other)?;
    let command = options.command.clone();
    let root = options.root.clone().map(absolute_from_cwd).transpose()?;
    let stdio = options.stdio;
    let store_root = root.as_deref().map(koru_channel::store_root_under);
    let segment = koru_channel::segment().to_owned();

    match command.as_str() {
        "serve" if stdio => {
            let log_root = store_root
                .clone()
                .or_else(koru_channel::store_root)
                .ok_or_else(|| {
                    std::io::Error::other("could not work out where this machine keeps Koru logs")
                })?;
            let _logging = init_logging(&log_root);
            let toolset_names = options.toolsets.map(|sets| {
                sets.enabled()
                    .map(|set| set.name().to_owned())
                    .collect::<Vec<_>>()
            });
            let config = RelayConfig {
                segment: segment.clone(),
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                explicit_root: root.clone(),
                toolsets: toolset_names,
                tool_pages: options.tool_pages,
                client_label: options.client_name,
                internal: options.internal,
                init_wait: MAX_INIT_WAIT,
                retry_interval: INIT_RETRY_INTERVAL,
            };
            let connector = IpcRelayConnector::new(segment, root);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let outcome = runtime.block_on(async move {
                run_stdio_relay(
                    &connector,
                    &config,
                    BufReader::new(tokio::io::stdin()),
                    tokio::io::stdout(),
                )
                .await
            });
            drop(runtime);
            match outcome {
                Ok(()) => {
                    tracing::info!("client disconnected; stopping");
                    Ok(())
                }
                Err(error) => {
                    tracing::error!(%error, "MCP relay ended with an error");
                    Err(Box::new(error))
                }
            }
        }
        "serve" => Err("use `koru-mcp serve --stdio`".into()),
        "doctor" => {
            let config = RelayConfig {
                segment: segment.clone(),
                client_version: env!("CARGO_PKG_VERSION").to_owned(),
                explicit_root: root.clone(),
                toolsets: None,
                tool_pages: None,
                client_label: None,
                internal: false,
                init_wait: MAX_INIT_WAIT,
                retry_interval: INIT_RETRY_INTERVAL,
            };
            let connector = IpcRelayConnector::new(segment, root);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let probed = runtime.block_on(connector.probe_doctor(&config.doctor_hello()));
            drop(runtime);
            match probed {
                Ok(report) => {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                    if !report.gateway_reachable {
                        return Err(format!(
                            "MCP worker reached, but gateway is not ready: {}",
                            report.gateway_status
                        )
                        .into());
                    }
                    Ok(())
                }
                Err(error) => {
                    let body = serde_json::json!({
                        "worker_reachable": false,
                        "error": error.to_string(),
                    });
                    println!("{}", serde_json::to_string_pretty(&body)?);
                    Err(Box::new(error))
                }
            }
        }
        "help" | "--help" | "-h" => {
            println!("koru-mcp {}", env!("CARGO_PKG_VERSION"));
            println!(
                "  koru-mcp serve --stdio [--root <path>] [--toolsets <list>] [--tool-pages on|off] [--client-name <name>]"
            );
            println!("  koru-mcp doctor [--root <path>]");
            println!("  documentation: {MODEL_RESOURCE_URI}");
            println!(
                "  toolsets: {}",
                koru_mcp_server::Toolset::ALL
                    .iter()
                    .map(|set| set.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("koru-mcp {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => Err(format!("unknown command: {command}").into()),
    }
}

struct Options {
    command: String,
    root: Option<PathBuf>,
    stdio: bool,
    tool_pages: Option<bool>,
    toolsets: Option<Toolsets>,
    client_name: Option<String>,
    internal: bool,
}

fn client_name(value: Option<&str>) -> Result<String, String> {
    let trimmed = value.map(str::trim).unwrap_or("");
    if trimmed.is_empty() {
        return Err("--client-name needs a non-empty name".into());
    }
    Ok(trimmed.chars().take(64).collect())
}

fn tool_pages(value: Option<&str>) -> Result<bool, String> {
    match value {
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        _ => Err("--tool-pages needs on or off".into()),
    }
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let command = args.next().unwrap_or_else(|| "help".into());
    let mut root = None;
    let mut stdio = false;
    let mut pages = None;
    let mut toolsets = None;
    let mut name = None;
    let mut internal = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--root" => root = Some(PathBuf::from(args.next().ok_or("--root needs a path")?)),
            "--stdio" => stdio = true,
            "--internal" => internal = true,
            "--tool-pages" => pages = Some(tool_pages(args.next().as_deref())?),
            "--toolsets" => {
                toolsets = Some(Toolsets::parse(&args.next().unwrap_or_default())?);
            }
            "--client-name" => name = Some(client_name(args.next().as_deref())?),
            _ => {
                if let Some(value) = arg.strip_prefix("--toolsets=") {
                    toolsets = Some(Toolsets::parse(value)?);
                } else if let Some(value) = arg.strip_prefix("--tool-pages=") {
                    pages = Some(tool_pages(Some(value))?);
                } else if let Some(value) = arg.strip_prefix("--client-name=") {
                    name = Some(client_name(Some(value))?);
                } else if let Some(value) = arg.strip_prefix("--root=") {
                    if value.is_empty() {
                        return Err("--root needs a path".into());
                    }
                    root = Some(PathBuf::from(value));
                } else {
                    return Err(format!("unknown argument: {arg}"));
                }
            }
        }
    }
    Ok(Options {
        command,
        root,
        stdio,
        tool_pages: pages,
        toolsets,
        client_name: name,
        internal,
    })
}

fn absolute_from_cwd(path: PathBuf) -> std::io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn serving_logging_creates_an_mcp_log_under_the_store_root() {
        let dir = tempfile::tempdir().expect("temporary store root");
        let logging = super::init_logging(dir.path());
        tracing::info!("mcp logging smoke test");
        drop(logging);

        let log_dir = dir.path().join(koru_log::LOG_DIR);
        let names = std::fs::read_dir(log_dir)
            .expect("MCP log directory")
            .map(|entry| {
                entry
                    .expect("MCP log entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect::<Vec<_>>();
        assert!(
            names.iter().any(|name| name.starts_with("koru-mcp.log.")),
            "expected a rotating MCP log, found {names:?}"
        );
    }

    #[test]
    fn a_cli_root_names_the_channel_and_discovery_uses_its_store_child() {
        let channel = std::path::Path::new(r"C:\a channel root");
        assert_eq!(
            koru_channel::store_root_under(channel),
            channel.join("store")
        );
    }

    #[test]
    fn tool_pages_flag_parses_both_forms_and_refuses_anything_else() {
        let parse = |args: &[&str]| super::parse_args(args.iter().map(|s| (*s).to_owned()));
        assert_eq!(parse(&["serve", "--stdio"]).unwrap().tool_pages, None);
        assert_eq!(
            parse(&["serve", "--stdio", "--tool-pages", "on"])
                .unwrap()
                .tool_pages,
            Some(true)
        );
        assert_eq!(
            parse(&["serve", "--stdio", "--tool-pages=off"])
                .unwrap()
                .tool_pages,
            Some(false)
        );
        assert!(parse(&["serve", "--stdio", "--tool-pages", "maybe"]).is_err());
        assert!(parse(&["serve", "--stdio", "--tool-pages"]).is_err());
    }

    #[test]
    fn toolsets_flag_parses_strictly_and_refuses_unknown_names() {
        let parse = |args: &[&str]| super::parse_args(args.iter().map(|s| (*s).to_owned()));
        assert_eq!(parse(&["serve", "--stdio"]).unwrap().toolsets, None);
        assert_eq!(
            parse(&["serve", "--stdio", "--toolsets", "docs,tasks"])
                .unwrap()
                .toolsets,
            Some(koru_mcp_server::Toolsets::parse("docs,tasks").unwrap())
        );
        assert_eq!(
            parse(&["serve", "--stdio", "--toolsets=chat"])
                .unwrap()
                .toolsets,
            Some(koru_mcp_server::Toolsets::parse("chat").unwrap())
        );
        assert!(parse(&["serve", "--stdio", "--toolsets", "nope"]).is_err());
        assert!(parse(&["serve", "--stdio", "--toolsets"]).is_err());
    }

    #[test]
    fn client_name_and_internal_flags_parse_cleanly() {
        let parse = |args: &[&str]| super::parse_args(args.iter().map(|s| (*s).to_owned()));
        let plain = parse(&["serve", "--stdio"]).unwrap();
        assert_eq!(plain.client_name, None);
        assert!(!plain.internal);

        let labeled = parse(&["serve", "--stdio", "--client-name", "CTO"]).unwrap();
        assert_eq!(labeled.client_name.as_deref(), Some("CTO"));
        assert!(!labeled.internal);

        let eq_form = parse(&["serve", "--stdio", "--client-name=  Research  "]).unwrap();
        assert_eq!(eq_form.client_name.as_deref(), Some("Research"));

        let internal = parse(&["serve", "--stdio", "--internal"]).unwrap();
        assert!(internal.internal);

        assert!(parse(&["serve", "--stdio", "--client-name", "   "]).is_err());
        assert!(parse(&["serve", "--stdio", "--client-name="]).is_err());
    }
}
