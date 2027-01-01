// SPDX-License-Identifier: MPL-2.0
//! Short-lived browser challenges. The URL never enters the transcript,
//! VM launch arguments, a persisted dialog subject or a diagnostic message.
//! Only an explicit click hands it to the Windows browser launcher.
use super::Stage;
use std::sync::mpsc;

pub(in crate::mainview) enum Progress {
    Stage(Stage),
    Challenge(SignIn),
}

pub(super) enum Answer {
    Paste(String),
    UseDeepSeek,
}

pub(in crate::mainview) struct SignIn {
    pub(super) provider: String,
    pub(super) url: String,
    pub(super) device: Option<String>,
    pub(super) key_for: Option<String>,
    pub(super) device_key_failed: bool,
    pub(super) answers: mpsc::Sender<Answer>,
    pub(super) opened: bool,
    pub(super) deadline: std::time::Instant,
}
impl SignIn {
    pub(super) fn profile_key(&self) -> &'static str {
        match self.provider.as_str() {
            "grok" => "grok",
            "claude" => "claude",
            "codex" => "codex",
            "antigravity" => "antigravity",
            "opencode" => "opencode",
            "muse" => "muse",
            _ => "",
        }
    }
    pub(super) fn provider_name(&self) -> &'static str {
        match self.provider.as_str() {
            "grok" => "Grok",
            "claude" => "Claude",
            "codex" => "Codex",
            "antigravity" => "Antigravity",
            "opencode" => "OpenCode",
            "muse" => "Muse",
            _ => "provider",
        }
    }
}

pub(super) fn valid_code(provider: &str, code: &str) -> bool {
    if provider == "antigravity" {
        return code.strip_prefix("4/").is_some_and(|body| {
            (18..=510).contains(&body.len())
                && body
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        });
    }
    provider == "claude"
        && (20..=512).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-#.".contains(&b))
}

pub(super) fn valid_api_key(text: &str) -> bool {
    (8..=512).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_graphic())
}

// Keep export scoped to DeepSeek. Even within one integration a user can
// have multiple connections. Only the explicitly active key is transferable.
fn active_deepseek_key(bytes: &[u8]) -> Option<String> {
    let records = serde_json::from_slice::<Vec<serde_json::Value>>(bytes).ok()?;
    if records.iter().any(|r| r["integrationID"] != "deepseek") {
        return None;
    }
    let mut active = records.iter().filter(|r| r["active"] == true);
    let value = &active.next()?["value"];
    if active.next().is_some() || value["type"] != "key" {
        return None;
    }
    value["key"]
        .as_str()
        .filter(|key| valid_api_key(key))
        .map(str::to_owned)
}

#[cfg(not(test))]
fn device_deepseek_key() -> Option<String> {
    use koru_session_runtime::providers::{ProbeCommand, ProbeLimits, run_probe_command};
    let args = [
        "opencode",
        "--standalone",
        "--log-level",
        "none",
        "auth",
        "export",
        "deepseek",
    ]
    .map(str::to_owned);
    let argv = koru_session_profiles::resolve_launch_argv(&args)?;
    let (program, arguments) = argv.split_first()?;
    let mut command = ProbeCommand::new(program).current_dir(std::env::temp_dir());
    for arg in arguments {
        command = command.arg(arg);
    }
    let output = run_probe_command(
        command,
        ProbeLimits {
            timeout: std::time::Duration::from_secs(15),
            maximum_output_bytes: 64 * 1024,
        },
    )
    .ok()?;
    if !output.success() {
        return None;
    }
    active_deepseek_key(output.stdout())
}

/// Whether a sign-in link a Pod sent for this agent may be shown: `https`
/// only, with no port, user or fragment, and only at a host and path this
/// build names for that agent.
///
/// The agents that sign in with a short code have no row here: Codex,
/// OpenCode and Muse. Their page is this build's own ([`device_page`]), and
/// a link a Pod sends for one of them is dropped even when it is that page.
fn allowed(kind: &str, text: &str) -> bool {
    if text.len() > 8192 || !text.bytes().all(|c| c.is_ascii_graphic() && c != b'\\') {
        return false;
    }
    let Ok(url) = url::Url::parse(text) else {
        return false;
    };
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match (kind, url.host_str(), url.path()) {
        ("grok", Some("cursor.com"), "/api/auth/login")
        | ("antigravity", Some("accounts.google.com"), "/o/oauth2/auth" | "/o/oauth2/v2/auth")
        | (
            "claude",
            Some("claude.ai" | "claude.com" | "platform.claude.com" | "console.anthropic.com"),
            "/oauth/authorize" | "/cai/oauth/authorize",
        ) => url.query().is_some(),
        _ => false,
    }
}

fn device(value: &str) -> bool {
    matches!(value.len(), 9 | 10)
        && value.bytes().enumerate().all(|(i, c)| {
            if i == 4 {
                c == b'-'
            } else {
                c.is_ascii_uppercase() || c.is_ascii_digit()
            }
        })
}

/// The page a person types a device code into, for the agents that sign in
/// on a Pod with one. The address is this build's own and never one a Pod
/// sent, so a Pod cannot put a real-looking code beside a page of its
/// choosing. `integration` is the part of an OpenCode model before the `/`.
///
/// An agent with no page here is shown no code.
///
/// Muse's is what `muse login` printed on a Pod's image on 2027-01-01: the
/// page, with the code in its address, and under it the code alone
/// (`ABCD-EFGH`, four capitals or digits either side of a hyphen).
fn device_page(provider: &str, integration: Option<&str>) -> Option<&'static str> {
    match (provider, integration) {
        ("codex", _) | ("opencode", Some("openai")) => Some("https://auth.openai.com/codex/device"),
        ("opencode", Some("opencode")) => Some("https://opencode.ai/console/device"),
        ("muse", _) => Some("https://auth.meta.com/oauth/device/"),
        _ => None,
    }
}

/// The address a person opens for a device code. Meta's page takes the code
/// in its address and asks the person to confirm it is the one they were
/// shown; the others ask for it to be typed. The code has passed [`device`],
/// so it is capitals, digits and one hyphen, and nothing of the address is
/// a Pod's.
fn device_address(provider: &str, integration: Option<&str>, code: &str) -> Option<String> {
    let page = device_page(provider, integration)?;
    Some(if provider == "muse" {
        format!("{page}?code={code}")
    } else {
        page.to_owned()
    })
}

/// What one line of a Pod's sign-in asks of the person, when this build
/// lets it be shown: the address to open, the code to use there, or the
/// OpenCode integration that wants an API key. Every other line is dropped.
fn challenge(
    provider: &str,
    integration: Option<&str>,
    line: &str,
) -> Option<(String, Option<String>, Option<String>)> {
    if provider == "opencode" && line == "KORU_KEY_REQUIRED" {
        let name = integration.filter(|id| !matches!(*id, "opencode" | "openai"))?;
        return Some((String::new(), None, Some(name.to_owned())));
    }
    if let Some(code) = line.strip_prefix("KORU_DEVICE ").filter(|v| device(v)) {
        let address = device_address(provider, integration, code)?;
        return Some((address, Some(code.to_owned()), None));
    }
    let url = line.strip_prefix("KORU_LINK ").unwrap_or(line);
    allowed(provider, url).then(|| (url.to_owned(), None, None))
}

#[cfg(not(test))]
pub(super) fn run(
    selector: &str,
    destination: Option<uuid::Uuid>,
    send: impl Fn(Progress),
) -> std::io::Result<Stage> {
    use std::{
        env,
        io::{self, BufRead, Read, Write},
        os::windows::process::CommandExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let Some(selection) = super::MoveSelection::parse(selector) else {
        return Ok(Stage::Failed);
    };
    if !selection.admitted(&super::Routes::read()?) {
        return Ok(Stage::Busy);
    }
    let kind = selection.provider;
    let (_, request) = selection.signin();
    // Native Pool sign-in always routes through the sibling `koru-bot-session.exe`.
    let exe = env::current_exe()?;
    let pool = selection.target == "s1";
    let Some(pod) = destination.filter(|_| pool) else {
        return Ok(Stage::Failed);
    };
    let light = selector
        .split(".tools-")
        .next()
        .is_some_and(|s| s.ends_with(".light"));
    let mut login = Command::new(exe.with_file_name("koru-bot-session.exe"));
    login
        .args(["login", if light { "light" } else { "resident" }])
        .arg(request)
        .arg(pod.to_string());
    crate::cloud_desktop::routes::apply_bot_session_env(&mut login);
    let mut child = login
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()?;
    let out = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let provider = kind.to_string();
    let integration = selection
        .model_name()
        .and_then(|id| id.split_once('/').map(|(name, _)| name.to_owned()));
    std::thread::spawn(move || {
        for line in io::BufReader::new(out.take(512 * 1024))
            .lines()
            .map_while(Result::ok)
        {
            if let Some(shown) = challenge(&provider, integration.as_deref(), &line) {
                let _ = tx.try_send(shown);
            }
        }
    });
    let mut answers = None;
    let mut offered = false;
    let mut key_requested = false;
    let mut deepseek_requested = false;
    let mut cancelled = false;
    let deadline = Instant::now() + Duration::from_secs(365);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(if cancelled {
                Stage::Cancelled
            } else if status.success() && (offered || selection.target == "s1") {
                Stage::SignedIn
            } else if status.code() == Some(75) {
                Stage::Busy
            } else {
                Stage::ChatUnavailable
            });
        }
        if Instant::now() >= deadline {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
            return Ok(if cancelled {
                Stage::Cancelled
            } else if offered {
                Stage::Expired
            } else {
                Stage::ChatUnavailable
            });
        }
        if !offered && let Ok((url, device, key_for)) = rx.try_recv() {
            let (sender, receiver) = mpsc::channel();
            answers = Some(receiver);
            offered = true;
            key_requested = key_for.is_some();
            deepseek_requested = key_for.as_deref() == Some("deepseek");
            send(Progress::Challenge(SignIn {
                provider: kind.to_string(),
                url,
                device,
                key_for,
                device_key_failed: false,
                answers: sender,
                deadline,
                opened: false,
            }));
        }
        if let Some(input) = &answers {
            match input.try_recv() {
                Ok(answer) => {
                    let code = match answer {
                        Answer::Paste(code) => code,
                        Answer::UseDeepSeek if kind == "opencode" && deepseek_requested => {
                            let Some(key) = device_deepseek_key() else {
                                let (sender, receiver) = mpsc::channel();
                                answers = Some(receiver);
                                deepseek_requested = false;
                                send(Progress::Challenge(SignIn {
                                    provider: kind.to_owned(),
                                    url: String::new(),
                                    device: None,
                                    key_for: Some("deepseek".into()),
                                    device_key_failed: true,
                                    answers: sender,
                                    deadline,
                                    opened: false,
                                }));
                                continue;
                            };
                            key
                        }
                        Answer::UseDeepSeek => continue,
                    };
                    answers = None;
                    if (valid_code(kind, &code) || (key_requested && valid_api_key(&code)))
                        && Instant::now() < deadline
                        && let Some(pipe) = child.stdin.as_mut()
                    {
                        let _ = writeln!(pipe, "{code}");
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    drop(child.stdin.take());
                    if pool {
                        let _ = child.kill();
                    }
                    cancelled = true;
                    answers = None;
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

#[cfg(test)]
mod tests;
