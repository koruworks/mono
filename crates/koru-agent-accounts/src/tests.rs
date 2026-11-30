// SPDX-License-Identifier: MPL-2.0

use super::*;

fn accounts() -> (tempfile::TempDir, Accounts) {
    let dir = tempfile::tempdir().unwrap();
    let person = dir.path().join("person");
    std::fs::create_dir_all(person.join(CLAUDE).join("skills")).unwrap();
    std::fs::write(
        person.join(CLAUDE).join("settings.json"),
        br#"{"apiKeyHelper":"x","theme":"dark"}"#,
    )
    .unwrap();
    std::fs::write(person.join(CLAUDE).join("CLAUDE.md"), b"mine").unwrap();
    std::fs::create_dir_all(person.join(CODEX)).unwrap();
    std::fs::write(
        person.join(CODEX).join("config.toml"),
        b"model = \"m\"
",
    )
    .unwrap();
    let accounts = Accounts::in_root(&dir.path().join("root")).with_person_homes(person);
    (dir, accounts)
}

/// **A new home is set up from the person's own** (D2): their skills linked,
/// their settings copied without what would outrank the login, Codex's
/// login kept in a file; and removing the account leaves their folders.
#[test]
fn a_new_home_links_and_copies_the_persons_setup() {
    let (dir, accounts) = accounts();
    let claude = accounts.add(CLAUDE).unwrap();
    let home = accounts.home(CLAUDE, &claude.id);
    assert!(home.join("skills").is_dir(), "linked");
    assert_eq!(std::fs::read(home.join("CLAUDE.md")).unwrap(), b"mine");
    let settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(home.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings, serde_json::json!({ "theme": "dark" }));
    let codex = accounts.add(CODEX).unwrap();
    let config =
        std::fs::read_to_string(accounts.home(CODEX, &codex.id).join("config.toml")).unwrap();
    assert!(config.starts_with("cli_auth_credentials_store = \"file\""));
    accounts.remove(&claude.id).unwrap();
    assert!(!home.exists());
    assert!(
        dir.path()
            .join("person")
            .join(CLAUDE)
            .join("skills")
            .is_dir(),
        "theirs untouched"
    );
}

fn ready(accounts: &Accounts, kind: &str) -> Account {
    let account = accounts.add(kind).unwrap();
    let id = account.id.clone();
    accounts
        .update(|registry| {
            let row = registry.account_mut(&id).unwrap();
            row.state = State::Ready;
            row.identity.email = Some(format!("{id}@example.com"));
        })
        .unwrap();
    accounts.read().account(&id).unwrap().clone()
}

#[test]
fn no_registry_is_system_default_for_every_agent() {
    let (_dir, accounts) = accounts();
    assert_eq!(accounts.read(), Registry::default());
    for kind in KINDS {
        assert_eq!(accounts.launch_env(kind), Ok(None));
    }
    assert_eq!(accounts.launch_env("opencode"), Ok(None));
}

#[test]
fn a_new_account_is_signing_in_and_not_launchable() {
    let (_dir, accounts) = accounts();
    let account = accounts.add(CLAUDE).unwrap();
    assert_eq!(account.state, State::SigningIn);
    let home = accounts.home(CLAUDE, &account.id);
    assert!(home.is_dir());
    assert!(home.parent().unwrap().join("owner.json").is_file());
    assert!(
        !accounts.set_active(CLAUDE, Some(&account.id)).unwrap(),
        "only a ready account can be made active"
    );
    assert_eq!(accounts.launch_env(CLAUDE), Ok(None));
}

#[test]
fn the_active_account_is_what_a_launch_runs_on() {
    let (_dir, accounts) = accounts();
    let account = ready(&accounts, CLAUDE);
    assert!(accounts.set_active(CLAUDE, Some(&account.id)).unwrap());
    let registry = accounts.read();
    assert_eq!(registry.generation, 1);
    let env = accounts.launch_env(CLAUDE).unwrap().unwrap();
    assert_eq!(env.account, account.id);
    assert_eq!(
        env.set,
        vec![(
            "CLAUDE_CONFIG_DIR".into(),
            accounts.home(CLAUDE, &account.id).into_os_string()
        )]
    );
    assert!(env.unset.contains(&"ANTHROPIC_API_KEY".into()));
    // Codex is untouched by Claude's account.
    assert_eq!(accounts.launch_env(CODEX), Ok(None));
    // Back to System default.
    assert!(accounts.set_active(CLAUDE, None).unwrap());
    assert_eq!(accounts.launch_env(CLAUDE), Ok(None));
    assert_eq!(accounts.read().generation, 2);
}

#[test]
fn an_active_account_that_needs_sign_in_refuses_rather_than_falls_back() {
    let (_dir, accounts) = accounts();
    let account = ready(&accounts, CODEX);
    accounts.set_active(CODEX, Some(&account.id)).unwrap();
    accounts
        .update(|registry| registry.account_mut(&account.id).unwrap().state = State::NeedsSignIn)
        .unwrap();
    assert_eq!(accounts.launch_env(CODEX), Err(LaunchRefusal::NeedsSignIn));
}

#[test]
fn removing_an_account_deletes_its_folder_and_returns_to_system_default() {
    let (_dir, accounts) = accounts();
    let account = ready(&accounts, CLAUDE);
    accounts.set_active(CLAUDE, Some(&account.id)).unwrap();
    let folder = accounts
        .home(CLAUDE, &account.id)
        .parent()
        .unwrap()
        .to_path_buf();
    accounts.remove(&account.id).unwrap();
    assert!(!folder.exists());
    let registry = accounts.read();
    assert!(registry.account(&account.id).is_none());
    assert!(registry.active.get(CLAUDE).is_none());
    assert_eq!(accounts.launch_env(CLAUDE), Ok(None));
}

#[test]
fn a_folder_not_provably_the_accounts_is_left_alone() {
    let (_dir, accounts) = accounts();
    let account = ready(&accounts, CLAUDE);
    let folder = accounts
        .home(CLAUDE, &account.id)
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::write(folder.join("owner.json"), br#"{"id":"someone-else"}"#).unwrap();
    accounts.remove(&account.id).unwrap();
    assert!(folder.exists(), "not deleted");
    assert!(accounts.read().account(&account.id).is_none());
}

#[test]
fn a_newer_registry_is_read_as_empty_and_never_written() {
    let (_dir, accounts) = accounts();
    std::fs::create_dir_all(accounts.registry_path().parent().unwrap()).unwrap();
    std::fs::write(
        accounts.registry_path(),
        br#"{"format":2,"generation":9,"active":{"claude":"x"},"accounts":[]}"#,
    )
    .unwrap();
    assert_eq!(accounts.read(), Registry::default());
    assert!(accounts.set_active(CLAUDE, None).is_err());
}

#[test]
fn claude_status_is_an_identity_only_for_a_subscription_login() {
    let status = serde_json::json!({
        "loggedIn": true, "authMethod": "claude.ai", "email": "ada@example.com",
        "orgName": "Ada's Organization", "subscriptionType": "max",
    });
    let identity = claude_identity(&status).unwrap();
    assert_eq!(identity.email.as_deref(), Some("ada@example.com"));
    assert_eq!(identity.plan.as_deref(), Some("max"));
    assert!(claude_identity(&serde_json::json!({ "loggedIn": false })).is_none());
    assert!(
        claude_identity(&serde_json::json!({ "loggedIn": true, "authMethod": "api_key" }))
            .is_none()
    );
}

#[test]
fn codex_auth_names_the_chatgpt_login() {
    use base64::Engine as _;
    let claims = serde_json::json!({
        "email": "ada@example.com",
        "https://api.openai.com/auth": { "chatgpt_plan_type": "pro" },
    });
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&claims).unwrap());
    let auth = serde_json::json!({ "tokens": { "id_token": format!("h.{payload}.s") } });
    let identity = codex_identity(&auth).unwrap();
    assert_eq!(identity.email.as_deref(), Some("ada@example.com"));
    assert_eq!(identity.plan.as_deref(), Some("pro"));
    assert!(codex_identity(&serde_json::json!({ "OPENAI_API_KEY": "k" })).is_none());
}

#[test]
fn copied_settings_drop_what_would_outrank_the_login() {
    let mut settings = serde_json::json!({
        "apiKeyHelper": "x",
        "env": { "ANTHROPIC_API_KEY": "k", "KEEP": "1" },
        "theme": "dark",
    });
    home::sanitize_claude_settings(&mut settings);
    assert_eq!(
        settings,
        serde_json::json!({ "env": { "KEEP": "1" }, "theme": "dark" })
    );
}

#[test]
fn codex_config_keeps_its_login_in_a_file() {
    let config = "model = \"gpt-5\"\ncli_auth_credentials_store = \"keyring\"\n[profiles.x]\nmodel = \"y\"\n";
    let out = home::codex_config_with_file_store(config);
    assert!(out.starts_with("cli_auth_credentials_store = \"file\"\n"));
    assert_eq!(out.matches("cli_auth_credentials_store").count(), 1);
    assert!(out.contains("[profiles.x]"));
}
