// SPDX-License-Identifier: MPL-2.0

use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

use koru_session_protocol::{ErrorCode, ProviderKind, SessionId, VersionNeed};

use super::config::{DEFAULT_EVENT_CAPACITY, DEFAULT_INPUT_BYTES};
use super::{CodexConfig, CodexControl, failure, provider_kind};
use crate::AttachmentPathResolver;
use crate::providers::{
    AgentCapabilities, AgentControl, AgentStart, CompatibilityProbe, ManagedProvider,
    ManagedProviderFactory, ManagedProviderRequest, ProbeCommand, ProbeLimits, ProviderDiagnostic,
    ProviderFailure, ProviderStage, ProviderVersion, ProviderWake, run_probe_command,
};

#[derive(Clone)]
pub struct CodexCompatibilityProbe {
    executable: OsString,
    working_directory: PathBuf,
    attachment_paths: Arc<dyn AttachmentPathResolver>,
    probe_accounts: Vec<Option<koru_agent_accounts::AccountEnv>>,
}

impl CodexCompatibilityProbe {
    pub fn new(
        executable: impl Into<OsString>,
        working_directory: impl Into<PathBuf>,
        attachment_paths: Arc<dyn AttachmentPathResolver>,
    ) -> Self {
        Self {
            executable: executable.into(),
            working_directory: working_directory.into(),
            attachment_paths,
            probe_accounts: vec![None],
        }
    }

    /// The account environments this probe tries in order when authenticating
    /// a session (managed accounts before/instead of System default).
    pub fn with_accounts(mut self, accounts: Vec<Option<koru_agent_accounts::AccountEnv>>) -> Self {
        self.probe_accounts = if accounts.is_empty() {
            vec![None]
        } else {
            accounts
        };
        self
    }

    fn try_accounts<T>(
        &self,
        mut run: impl FnMut(Option<koru_agent_accounts::AccountEnv>) -> Result<T, ProviderFailure>,
    ) -> Result<T, ProviderFailure> {
        let mut last_auth_error = None;
        for account in &self.probe_accounts {
            match run(account.clone()) {
                Ok(value) => return Ok(value),
                Err(error) if error.diagnostic == ProviderDiagnostic::AuthenticationRequired => {
                    last_auth_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_auth_error.expect("probe_accounts is never empty"))
    }

    pub(super) fn version(&self, limits: ProbeLimits) -> Result<ProviderVersion, ProviderFailure> {
        let output = run_probe_command(
            ProbeCommand::new(self.executable.clone()).arg("--version"),
            limits,
        )?;
        read_print(output.success(), output.stdout())
    }
}

/// **A `codex --version` run's answer**: the last word it printed
/// (`codex-cli 0.166.0`), as a version. A run that failed or printed nothing
/// is the program not starting (`version_print`), never a refused version;
/// a print with no readable version is refused with none found. Whether
/// Koru accepts it is [`admit`]'s question.
pub(super) fn read_print(success: bool, stdout: &[u8]) -> Result<ProviderVersion, ProviderFailure> {
    let unreadable = || refused(None);
    let printed =
        crate::providers::discovery::version_print(success, stdout)?.ok_or_else(unreadable)?;
    let version = printed
        .split_ascii_whitespace()
        .last()
        .ok_or_else(unreadable)?;
    ProviderVersion::from_str(version).map_err(|_| unreadable())
}

/// `version`, if Koru runs it (`codex_version_supported`); refused, naming
/// it and the floor, if not.
pub(super) fn admit(version: ProviderVersion) -> Result<ProviderVersion, ProviderFailure> {
    if super::codex_version_supported(version.as_str()) {
        Ok(version)
    } else {
        Err(refused(Some(version)))
    }
}

fn refused(found: Option<ProviderVersion>) -> ProviderFailure {
    // Anything at or above the newest reviewed release runs, so a refusal
    // names that release as the one to update to.
    let newest = Some(VersionNeed::AtLeast(super::CODEX_FLOOR.to_owned()));
    let diagnostic = if found.is_some() {
        ProviderDiagnostic::VersionRejected
    } else {
        ProviderDiagnostic::InvalidVersion
    };
    failure(
        ErrorCode::ProviderIncompatible,
        ProviderStage::Version,
        diagnostic,
    )
    .refusing(found, newest)
}

/// Root-owned production factory. It resolves no paths and performs the exact
/// reviewed version gate before returning one unstarted session control.
#[derive(Clone)]
pub struct CodexFactory {
    attachment_paths: Arc<dyn AttachmentPathResolver>,
    limits: ProbeLimits,
    accounts: Option<koru_agent_accounts::Accounts>,
}

impl CodexFactory {
    pub fn new(attachment_paths: Arc<dyn AttachmentPathResolver>) -> Self {
        Self {
            attachment_paths,
            limits: ProbeLimits::default(),
            accounts: None,
        }
    }

    /// Managed accounts for probing readiness, models and commands.
    pub fn with_accounts(mut self, accounts: koru_agent_accounts::Accounts) -> Self {
        self.accounts = Some(accounts);
        self
    }

    fn probe_accounts(&self) -> Vec<Option<koru_agent_accounts::AccountEnv>> {
        self.accounts
            .as_ref()
            .map(|accounts| accounts.probe_candidates(koru_agent_accounts::CODEX))
            .unwrap_or_else(|| vec![None])
    }
}

impl ManagedProviderFactory for CodexFactory {
    fn supports_model_selection(&self) -> bool {
        true
    }

    /// The app-server's `model/list`, from a process started for the
    /// question and shut down after it.
    fn discover_models(
        &self,
        executable: OsString,
        working_directory: PathBuf,
    ) -> Result<koru_session_protocol::ProviderModels, ProviderFailure> {
        let executable = crate::providers::resolve_probe_executable(&executable)?;
        let probe = CodexCompatibilityProbe::new(
            executable.clone(),
            working_directory.clone(),
            Arc::clone(&self.attachment_paths),
        )
        .with_accounts(self.probe_accounts());
        let version = admit(probe.version(self.limits)?)?;
        probe.try_accounts(|account| {
            let config = CodexConfig::new(
                executable.clone(),
                working_directory.clone(),
                version.clone(),
                Arc::clone(&self.attachment_paths),
            )?
            .with_account(account);
            CodexControl::new(config).discover_models()
        })
    }

    /// The folder's skills from the app-server's own `skills/list` (koru-ai
    /// D121), from a process started for the question and shut down after
    /// it.
    fn discover_commands(
        &self,
        executable: OsString,
        working_directory: PathBuf,
    ) -> Result<Vec<koru_session_protocol::AgentCommand>, ProviderFailure> {
        let executable = crate::providers::resolve_probe_executable(&executable)?;
        let probe = CodexCompatibilityProbe::new(
            executable.clone(),
            working_directory.clone(),
            Arc::clone(&self.attachment_paths),
        )
        .with_accounts(self.probe_accounts());
        let version = admit(probe.version(self.limits)?)?;
        probe.try_accounts(|account| {
            let config = CodexConfig::new(
                executable.clone(),
                working_directory.clone(),
                version.clone(),
                Arc::clone(&self.attachment_paths),
            )?
            .with_account(account);
            CodexControl::new(config).discover_commands()
        })
    }

    /// Codex advertises no modes; Koru gives it three (koru-ai D7).
    fn fixed_modes(&self) -> Option<koru_session_protocol::AgentModes> {
        Some(super::modes::offered())
    }

    fn compatibility_probe(
        &self,
        executable: OsString,
        working_directory: PathBuf,
    ) -> Result<Box<dyn CompatibilityProbe>, ProviderFailure> {
        let executable = crate::providers::resolve_probe_executable(&executable)?;
        Ok(Box::new(
            CodexCompatibilityProbe::new(
                executable,
                working_directory,
                Arc::clone(&self.attachment_paths),
            )
            .with_accounts(self.probe_accounts()),
        ))
    }

    fn create(&self, request: ManagedProviderRequest) -> Result<ManagedProvider, ProviderFailure> {
        // A chosen model rides to `thread/start` and a chosen effort to
        // every `turn/start`; one the model does not list is refused when the
        // thread starts (protocol v16, `LaunchSelection`).
        if request
            .delegation
            .as_ref()
            .is_some_and(|launch| launch.model.is_some())
        {
            return Err(failure(
                ErrorCode::CapabilityNotNegotiated,
                ProviderStage::Initialize,
                ProviderDiagnostic::HandshakeRejected,
            ));
        }
        if request.provider != provider_kind() {
            return Err(failure(
                ErrorCode::ProviderIncompatible,
                ProviderStage::Version,
                ProviderDiagnostic::VersionRejected,
            ));
        }
        let probe = CodexCompatibilityProbe::new(
            request.executable.clone(),
            request.working_directory.clone(),
            Arc::clone(&self.attachment_paths),
        );
        let version = admit(probe.version(self.limits)?)?;
        let config = CodexConfig::new(
            request.executable,
            request.working_directory,
            version,
            Arc::clone(&self.attachment_paths),
        )?
        .with_delegation(request.delegation)
        .with_selection(request.selection)
        .with_mcp_servers(request.mcp_servers)
        .with_questions(request.questions)
        .with_account(request.account)
        .with_accounts_sessions_dir(
            self.accounts
                .as_ref()
                .map(|accounts| accounts.sessions_dir().to_path_buf()),
        );
        let wake: Arc<dyn ProviderWake> = config.wake.clone();
        Ok(ManagedProvider {
            control: Box::new(CodexControl::new(config)),
            wake,
        })
    }
}

impl CompatibilityProbe for CodexCompatibilityProbe {
    fn provider(&self) -> ProviderKind {
        provider_kind()
    }

    fn raw_available(&self) -> bool {
        run_probe_command(
            ProbeCommand::new(self.executable.clone()).arg("--version"),
            ProbeLimits::default(),
        )
        .is_ok_and(|output| output.success())
    }

    fn probe(&self, limits: ProbeLimits) -> Result<AgentCapabilities, ProviderFailure> {
        let version = admit(self.version(limits)?)?;
        self.try_accounts(|account| {
            let config = CodexConfig::new(
                self.executable.clone(),
                self.working_directory.clone(),
                version.clone(),
                Arc::clone(&self.attachment_paths),
            )?
            .with_account(account)
            .with_limits(
                limits.maximum_output_bytes.max(1),
                DEFAULT_INPUT_BYTES,
                DEFAULT_EVENT_CAPACITY,
                limits.timeout,
                limits.timeout,
            )?;
            let mut control = CodexControl::new(config);
            let capabilities = control.start(AgentStart::fresh(SessionId::mint(), None))?;
            control.shutdown()?;
            Ok(capabilities)
        })
    }
}
