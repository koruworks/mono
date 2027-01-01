// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::bots::cloud_pods::state::CloudPodsAction;
use koru_agent_wire::{AccountStage, BotPod, PodProviderBot};
use koru_workspace_host::View;

const SCOPE: u64 = 11;

fn account(
    id: &str,
    agent: &str,
    alias: &str,
    generation: u64,
    shared: bool,
    bots: &[(Uuid, bool)],
) -> PodProviderAccount {
    PodProviderAccount {
        account_id: id.into(),
        provider: agent.into(),
        account_alias: alias.into(),
        binding_generation: generation,
        shared,
        bots: bots
            .iter()
            .map(|(bot, is_override)| PodProviderBot {
                bot_id: bot.to_string(),
                is_override: *is_override,
            })
            .collect(),
    }
}

/// A signed-in window with one Bot on one Pod that keeps sign-ins.
fn hosted() -> (MainView, String, BotId, String) {
    let (mut view, _) = crate::mainview::harness::on_document();
    let ws = view.current_workspace().unwrap();
    let home = koru_store_core::ids::WorkspaceId::from_uuid(ws.as_uuid());
    let account_id = Uuid::new_v4().to_string();
    view.account_state.stage = AccountStage::SignedIn;
    view.account_state.active_scope = SCOPE;
    view.account_state.active_account_id = Some(account_id.clone());
    let bot = crate::bots::tests::bot(BotId::mint(), home, "Claudio", false);
    view.explore
        .bots_mut()
        .listed_for_test(vec![bot.clone().into()]);
    let pod_id = Uuid::new_v4().to_string();
    let pod = BotPod {
        id: pod_id.clone(),
        name: "Studio".into(),
        status: "online".into(),
        region: "eu".into(),
        desktop: true,
        bots: vec![bot.id.as_uuid().to_string()],
        protocol_version: Some(4),
        ..Default::default()
    };
    view.cloud_watch
        .routes
        .set_pods_for_test(&view.account_state, vec![pod]);
    view.pane_requests.clear();
    (view, account_id, bot.id, pod_id)
}

/// The requests Koru handed the Agent since the last look.
fn sent(view: &mut MainView) -> Vec<(CommandSubmissionId, AccountCommand)> {
    view.pane_requests
        .drain(..)
        .filter_map(|request| match request {
            PaneRequest::AccountTracked {
                submission,
                owner_scope,
                command,
            } => {
                assert_eq!(owner_scope, SCOPE);
                Some((submission, command))
            }
            _ => None,
        })
        .collect()
}

/// The Agent takes the request and later answers it, on the same path
/// every account answer arrives by.
fn answer(
    view: &mut MainView,
    submission: CommandSubmissionId,
    generation: u64,
    result: AccountOperationResult,
) {
    assert!(view.account_command_admitted(CommandAdmission {
        submission,
        owner_scope: SCOPE,
        generation,
    }));
    assert!(view.account_scoped_result(SCOPE, generation, result));
}

fn said(view: &MainView) -> String {
    view.toast
        .as_ref()
        .map(|(toast, _)| toast.message().to_owned())
        .unwrap_or_default()
}

fn question(view: &MainView) -> String {
    let (dialog, _) = view.confirm.as_ref().expect("a question is up");
    dialog.description().into_owned()
}

#[test]
fn a_bot_is_asked_once_about_the_sign_in_it_would_use() {
    let bot = Uuid::from_u128(7);
    let other = Uuid::from_u128(8);
    let alias =
        |found: Option<&PodProviderAccount>| found.map(|account| account.account_alias.clone());
    // No sign-in for its agent on the Pod: nothing to be shown.
    assert!(would_use(&[], "codex", bot).is_none());
    let grok = account("a-1", "grok", "team", 1, true, &[(other, false)]);
    assert!(would_use(std::slice::from_ref(&grok), "codex", bot).is_none());

    // The Pod's shared sign-in for its agent, which other Bots use.
    let shared = account("a-2", "codex", "work", 3, true, &[(other, false)]);
    let list = [grok.clone(), shared.clone()];
    let found = would_use(&list, "codex", bot).expect("the Bot would start using it");
    assert_eq!(found.account_alias, "work");

    // The Pod lists the Bot under it already: it said yes before.
    let agreed = account(
        "a-2",
        "codex",
        "work",
        4,
        true,
        &[(other, false), (bot, false)],
    );
    assert!(would_use(&[grok.clone(), agreed], "codex", bot).is_none());

    // The Bot has a sign-in of its own for this agent: it keeps that one,
    // and the shared one is not put to it.
    let own = account("a-3", "codex", "solo", 1, false, &[(bot, true)]);
    assert!(would_use(&[shared.clone(), own], "codex", bot).is_none());

    // The first Bot of an agent signed in on the Pod and nobody shares that
    // sign-in yet: it is the Pod's sign-in for the agent, so the next Bot
    // would start using it. Another agent's Bot would not.
    let first = account("a-5", "codex", "first", 1, false, &[(other, false)]);
    let list = [grok.clone(), first.clone()];
    assert_eq!(alias(would_use(&list, "codex", bot)), Some("first".into()));
    assert!(would_use(&list, "muse", bot).is_none());
    // The Bot that made it is not asked about its own sign-in.
    assert!(would_use(&list, "codex", other).is_none());

    // Of two accounts one Bot each uses, the first by its id, wherever the
    // list has it: the Pod picks the same one when the Bot arrives.
    let sooner = account(
        "a-4",
        "codex",
        "sooner",
        1,
        false,
        &[(Uuid::from_u128(9), false)],
    );
    for list in [
        [first.clone(), sooner.clone()],
        [sooner.clone(), first.clone()],
    ] {
        assert_eq!(alias(would_use(&list, "codex", bot)), Some("sooner".into()));
    }
    // The account Bots share comes before one a single Bot uses, whatever
    // its id.
    let last = account("a-9", "codex", "shared", 2, true, &[(other, false)]);
    let list = [sooner.clone(), first.clone(), last];
    assert_eq!(alias(would_use(&list, "codex", bot)), Some("shared".into()));

    // An account no Bot uses is not on the Pod any more: it is not offered,
    // and it does not stand in front of one that is.
    let gone = account("a-0", "codex", "gone", 5, false, &[]);
    assert!(would_use(std::slice::from_ref(&gone), "codex", bot).is_none());
    assert_eq!(
        alias(would_use(&[gone, first], "codex", bot)),
        Some("first".into())
    );
}

#[test]
fn shared_accounts_count_only_the_bots_that_share_them() {
    let (a, b, c) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
    let list = [
        account(
            "a-1",
            "codex",
            "work",
            7,
            true,
            &[(a, false), (b, false), (c, true)],
        ),
        account("a-2", "claude", "solo", 2, false, &[(c, true)]),
        account("a-3", "grok", "team", 1, true, &[]),
    ];
    let accounts = shared(&list);
    assert_eq!(accounts.len(), 2);
    assert_eq!(
        row(koru_i18n::Lang::En, &accounts[0]),
        "Codex · work · Bots: 2"
    );
    assert_eq!(
        row(koru_i18n::Lang::En, &accounts[1]),
        "Grok · team · Bots: 0"
    );
    assert_eq!(accounts[0].generation, 7);
    // Nothing but the alias the Pod gave an account can be printed of it.
    assert!(!format!("{:?}", accounts[0]).contains("work"));

    // Muse's shared sign-in is named as people know it, and a Muse Bot that
    // would start using it is asked about it like any other.
    let muse = [account("a-4", "muse", "studio", 2, true, &[(a, false)])];
    assert_eq!(
        row(koru_i18n::Lang::En, &shared(&muse)[0]),
        "Muse · studio · Bots: 1"
    );
    assert_eq!(
        would_use(&muse, "muse", b).map(|found| found.account_alias.as_str()),
        Some("studio")
    );
    assert!(would_use(&muse, "muse", a).is_none());
    assert!(would_use(&muse, "grok", b).is_none());
}

#[test]
fn a_confirmed_revoke_repeats_the_generation_the_list_showed_through_the_agent() {
    let (mut view, account_id, bot, pod_id) = hosted();
    let other = Uuid::new_v4();
    let listing = |bot: BotId| AccountOperationResult::PodProviders {
        pod_id: pod_id.clone(),
        providers: vec![
            account(
                "acct-1",
                "codex",
                "work",
                7,
                true,
                &[(bot.as_uuid(), false), (other, false)],
            ),
            account("acct-2", "claude", "solo", 3, false, &[(other, true)]),
        ],
    };
    assert!(view.handle_cloud_pods_action(CloudPodsAction::SharedSignIns(pod_id.clone())));

    // First a read, and nothing else.
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    assert!(matches!(
        command,
        AccountCommand::ListPodProviders { ref account, pod_id: ref pod }
            if *account == account_id && *pod == pod_id
    ));
    assert!(view.confirm.is_none());
    answer(&mut view, submission, 5, listing(bot));

    // The question names the Pod, the agent, the alias and how many Bots.
    // Nothing has been asked of the Pod yet.
    let shown = question(&view);
    assert!(shown.contains("Codex · work · Bots: 2"), "{shown}");
    assert!(
        shown.contains("A Bot with its own sign-in keeps it."),
        "{shown}"
    );
    assert!(
        !shown.contains("solo") && !shown.contains("acct-"),
        "{shown}"
    );
    assert!(sent(&mut view).is_empty());

    // No: nothing is sent.
    assert!(view.settle_confirm(false));
    assert!(view.confirm.is_none() && sent(&mut view).is_empty());

    // Asked again, and yes: one request, for that account, with the
    // generation the list showed.
    assert!(view.handle_cloud_pods_action(CloudPodsAction::SharedSignIns(pod_id.clone())));
    let (submission, _) = sent(&mut view).remove(0);
    answer(&mut view, submission, 55, listing(bot));
    assert!(view.settle_confirm(true));
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    let AccountCommand::RevokeSharedPodProvider {
        account,
        pod_id: pod,
        provider_account_id,
        expected_generation,
    } = command
    else {
        panic!("expected the revoke");
    };
    assert_eq!((account, pod), (account_id, pod_id.clone()));
    assert_eq!(
        (provider_account_id.as_str(), expected_generation),
        ("acct-1", 7)
    );
    answer(
        &mut view,
        submission,
        6,
        AccountOperationResult::SharedPodProviderRevoked {
            pod_id,
            provider_account_id: "acct-1".into(),
            revocation_seq: 12,
            affected_bots: vec![bot.as_uuid().to_string(), other.to_string()],
        },
    );
    assert_eq!(
        said(&view),
        "Signed out of the shared account. Bots signed out: 2."
    );
    assert!(view.confirm.is_none() && sent(&mut view).is_empty());
    assert!(!view.sign_in_pending());
}

#[test]
fn a_stale_revoke_answered_binding_changed_reads_the_list_again_and_asks_again() {
    let (mut view, _, bot, pod_id) = hosted();
    let providers = |generation, bots: &[(Uuid, bool)]| AccountOperationResult::PodProviders {
        pod_id: pod_id.clone(),
        providers: vec![account("acct-1", "codex", "work", generation, true, bots)],
    };
    assert!(view.handle_cloud_pods_action(CloudPodsAction::SharedSignIns(pod_id.clone())));
    let (submission, _) = sent(&mut view).remove(0);
    answer(
        &mut view,
        submission,
        1,
        providers(7, &[(bot.as_uuid(), false)]),
    );
    assert!(view.settle_confirm(true));
    let (submission, command) = sent(&mut view).remove(0);
    assert!(matches!(
        command,
        AccountCommand::RevokeSharedPodProvider {
            expected_generation: 7,
            ..
        }
    ));

    // The Pod: this account changed since you read it (409 binding_changed,
    // as the Agent hands it on). Nothing was signed out.
    answer(
        &mut view,
        submission,
        2,
        AccountOperationResult::Failed {
            code: "binding_changed".into(),
        },
    );
    // Koru reads the list again, with a read, and does not send the revoke
    // a second time on its own.
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    assert!(matches!(command, AccountCommand::ListPodProviders { .. }));
    assert!(view.confirm.is_none());
    let joined = Uuid::new_v4();
    answer(
        &mut view,
        submission,
        3,
        providers(8, &[(bot.as_uuid(), false), (joined, false)]),
    );

    // The person is asked again, told why, and shown what is there now.
    let shown = question(&view);
    assert!(
        shown.starts_with("This sign-in changed while you were looking."),
        "{shown}"
    );
    assert!(shown.contains("Codex · work · Bots: 2"), "{shown}");
    assert!(sent(&mut view).is_empty());
    assert!(view.settle_confirm(true));
    let (submission, command) = sent(&mut view).remove(0);
    assert!(matches!(
        command,
        AccountCommand::RevokeSharedPodProvider {
            expected_generation: 8,
            ..
        }
    ));

    // A revoke that may or may not have reached the Pod is not called a
    // failure: the list is read again, and the person sees what is there.
    assert!(view.account_command_failed(CommandFailure {
        submission,
        uncertain: true,
    }));
    let (submission, command) = sent(&mut view).remove(0);
    assert!(matches!(command, AccountCommand::ListPodProviders { .. }));
    answer(
        &mut view,
        submission,
        40,
        providers(8, &[(bot.as_uuid(), false)]),
    );
    assert!(!question(&view).contains("changed while you were looking"));
    assert!(view.settle_confirm(true));
    let (submission, _) = sent(&mut view).remove(0);

    // A service too busy to answer, or anything else that is not a yes: it
    // is worth trying again later, and Koru does not try again by itself.
    answer(
        &mut view,
        submission,
        4,
        AccountOperationResult::Failed {
            code: "bot_session_unavailable".into(),
        },
    );
    assert_eq!(
        said(&view),
        "Couldn’t change the sign-in. Try again in a moment."
    );
    assert!(view.confirm.is_none() && sent(&mut view).is_empty());
}

#[test]
fn several_shared_accounts_are_ticked_and_signed_out_one_request_at_a_time() {
    let (mut view, _, bot, pod_id) = hosted();
    assert!(view.handle_cloud_pods_action(CloudPodsAction::SharedSignIns(pod_id.clone())));
    let (submission, _) = sent(&mut view).remove(0);
    answer(
        &mut view,
        submission,
        1,
        AccountOperationResult::PodProviders {
            pod_id: pod_id.clone(),
            providers: vec![
                account(
                    "acct-1",
                    "codex",
                    "work",
                    7,
                    true,
                    &[(bot.as_uuid(), false)],
                ),
                account(
                    "acct-2",
                    "grok",
                    "team",
                    2,
                    true,
                    &[(Uuid::new_v4(), false)],
                ),
            ],
        },
    );
    // None is ticked for the person, and a yes with none ticked does
    // nothing and leaves the question up.
    assert!(view.settle_confirm(true));
    assert!(view.confirm.is_some() && sent(&mut view).is_empty());

    // "All", then yes: one request at a time.
    assert!(view.confirm.as_mut().unwrap().0.activate_option(0));
    assert!(view.settle_confirm(true));
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    assert!(matches!(
        command,
        AccountCommand::RevokeSharedPodProvider { ref provider_account_id, expected_generation: 7, .. }
            if provider_account_id == "acct-1"
    ));
    let done = |account: &str, bots: usize| AccountOperationResult::SharedPodProviderRevoked {
        pod_id: pod_id.clone(),
        provider_account_id: account.into(),
        revocation_seq: 1,
        affected_bots: (0..bots).map(|_| Uuid::new_v4().to_string()).collect(),
    };
    answer(&mut view, submission, 2, done("acct-1", 1));
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    assert!(matches!(
        command,
        AccountCommand::RevokeSharedPodProvider { ref provider_account_id, expected_generation: 2, .. }
            if provider_account_id == "acct-2"
    ));
    answer(&mut view, submission, 3, done("acct-2", 2));
    assert_eq!(
        said(&view),
        "Signed out of the shared account. Bots signed out: 3."
    );
    assert!(sent(&mut view).is_empty());
}

#[test]
fn disconnecting_one_bot_asks_first_and_names_only_that_bot_and_its_agent() {
    let (mut view, account_id, bot, pod_id) = hosted();
    assert!(view.handle_cloud_pods_action(CloudPodsAction::DisconnectBotSignIn(bot)));
    let shown = question(&view);
    assert!(
        shown.contains("Only Claudio stops using its sign-in on Studio."),
        "{shown}"
    );
    assert!(sent(&mut view).is_empty());
    assert!(view.settle_confirm(true));
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    let AccountCommand::DisconnectBotProvider {
        account,
        pod_id: pod,
        bot_id,
        provider,
    } = command
    else {
        panic!("expected the disconnect");
    };
    assert_eq!((account, pod), (account_id, pod_id.clone()));
    assert_eq!(
        (bot_id, provider.as_str()),
        (bot.as_uuid().to_string(), "codex")
    );
    answer(
        &mut view,
        submission,
        1,
        AccountOperationResult::BotProviderDisconnected {
            pod_id: pod_id.clone(),
            bot_id: bot.as_uuid().to_string(),
            provider: "codex".into(),
            revocation_seq: 4,
        },
    );
    assert_eq!(said(&view), "Claudio is disconnected from its sign-in.");

    // A request the Agent could not take at all says so, and sends nothing
    // more.
    assert!(view.handle_cloud_pods_action(CloudPodsAction::DisconnectBotSignIn(bot)));
    assert!(view.settle_confirm(true));
    let (submission, _) = sent(&mut view).remove(0);
    assert!(view.account_command_failed(CommandFailure {
        submission,
        uncertain: false,
    }));
    assert_eq!(
        said(&view),
        "Couldn’t change the sign-in. Try again in a moment."
    );
    assert!(sent(&mut view).is_empty() && !view.sign_in_pending());

    // A Pod that keeps no sign-ins is offered neither action.
    let mut older = view.current_cloud_pods().to_vec();
    older[0].protocol_version = Some(3);
    let state = view.account_state.clone();
    view.cloud_watch.routes.set_pods_for_test(&state, older);
    assert!(!view.handle_cloud_pods_action(CloudPodsAction::DisconnectBotSignIn(bot)));
    assert!(!view.handle_cloud_pods_action(CloudPodsAction::SharedSignIns(pod_id)));
    assert!(view.confirm.is_none() && sent(&mut view).is_empty());
}

#[test]
fn a_move_to_a_pod_shows_the_shared_sign_in_first_and_goes_on_only_after_a_yes() {
    let (mut view, account_id, bot, pod_id) = hosted();
    let pod = Uuid::parse_str(&pod_id).unwrap();
    let other = Uuid::new_v4();
    let go = |view: &mut MainView| {
        view.toast = None;
        view.confirm_grok_reply(7, bot, Uuid::new_v4(), "s1.current".into(), Some(pod))
    };
    let providers = |bots: &[(Uuid, bool)]| AccountOperationResult::PodProviders {
        pod_id: pod_id.clone(),
        providers: vec![account("acct-1", "codex", "work", 7, true, bots)],
    };

    // The move stops for a read of the Pod's sign-ins. Nothing else starts.
    assert!(go(&mut view));
    let mut asked = sent(&mut view);
    assert_eq!(asked.len(), 1);
    let (submission, command) = asked.remove(0);
    assert!(matches!(
        command,
        AccountCommand::ListPodProviders { ref account, pod_id: ref asked_pod }
            if *account == account_id && *asked_pod == pod_id
    ));
    assert!(view.cloud_check.is_none() && view.sign_in_pending());
    answer(&mut view, submission, 1, providers(&[(other, false)]));

    // The person is shown which sign-in the Bot would use and what that
    // means, by its alias only.
    let shown = question(&view);
    assert!(
        shown.contains("Claudio will use the Codex sign-in “work” that is already on this Pod."),
        "{shown}"
    );
    assert!(
        shown.contains("Koru asks this once for each Bot."),
        "{shown}"
    );
    assert!(view.cloud_check.is_none());
    // No: the Bot stays where it is and nothing is sent.
    assert!(view.settle_confirm(false));
    assert!(view.confirm.is_none() && view.cloud_check.is_none());
    assert!(sent(&mut view).is_empty() && view.toast.is_none());

    // Yes: the move goes on to its own checks. (This window has no tab for
    // the Bot, which is what those checks then say.)
    assert!(go(&mut view));
    let (submission, _) = sent(&mut view).remove(0);
    answer(&mut view, submission, 2, providers(&[(other, false)]));
    assert!(view.settle_confirm(true));
    assert_eq!(
        said(&view),
        "The bot or workspace changed. Try moving it again."
    );

    // The Pod lists the Bot under the account already: it is not asked
    // again, and the move goes straight on.
    assert!(go(&mut view));
    let (submission, _) = sent(&mut view).remove(0);
    answer(
        &mut view,
        submission,
        3,
        providers(&[(other, false), (bot.as_uuid(), false)]),
    );
    assert!(view.confirm.is_none());
    assert_eq!(
        said(&view),
        "The bot or workspace changed. Try moving it again."
    );

    // The sign-ins could not be read, for any reason: the person was not
    // shown anything, so the Bot does not move.
    assert!(go(&mut view));
    let (submission, _) = sent(&mut view).remove(0);
    answer(
        &mut view,
        submission,
        4,
        AccountOperationResult::Failed {
            code: "bot_session_unavailable".into(),
        },
    );
    assert!(view.confirm.is_none() && view.cloud_check.is_none());
    assert_eq!(
        said(&view),
        "Koru couldn’t read the sign-ins on this Pod, so nothing was changed. Try again in a moment."
    );

    // A Pod that keeps no sign-ins is not asked: the move goes on as it
    // always did.
    let mut older = view.current_cloud_pods().to_vec();
    older[0].protocol_version = Some(3);
    let state = view.account_state.clone();
    view.cloud_watch.routes.set_pods_for_test(&state, older);
    assert!(go(&mut view));
    assert!(sent(&mut view).is_empty() && !view.sign_in_pending());
    assert_eq!(
        said(&view),
        "The bot or workspace changed. Try moving it again."
    );

    // The Move picker read its own list, and that list says the Pod keeps
    // sign-ins: the question is asked whatever the watcher has read.
    view.cloud_watch.sign_in_pods.insert(pod, "Annex".into());
    assert!(go(&mut view));
    let (submission, _) = sent(&mut view).remove(0);
    answer(&mut view, submission, 5, providers(&[(other, false)]));
    assert_eq!(
        view.confirm.as_ref().unwrap().0.title(),
        "Use the sign-in on Studio?"
    );
    let state = view.account_state.clone();
    view.cloud_watch
        .routes
        .set_pods_for_test(&state, Vec::new());
    assert!(view.settle_confirm(false) && go(&mut view));
    let (submission, _) = sent(&mut view).remove(0);
    answer(&mut view, submission, 6, providers(&[(other, false)]));
    assert_eq!(
        view.confirm.as_ref().unwrap().0.title(),
        "Use the sign-in on Annex?"
    );
}

/// The three questions, in every language and with the longest names a Pod,
/// a Bot and an alias may have: everything that is painted sits inside the
/// dialog, the dialog sits inside the window, and every answer an assistive
/// technology is told of has a label and a place.
#[test]
fn the_sign_in_questions_have_painted_bounds_and_named_answers_in_every_language() {
    use koru_ui::confirm::Outcome;
    let viewport = (1120., 704.);
    let pod = "Studio Pod with the longest name a Pod may have"; // 47 of 48
    let bot = "Claudio the long-named research assistant";
    let alias = "a".repeat(64);
    let accounts = |n: usize| -> Vec<Shared> {
        shared(
            &(0..n)
                .map(|i| {
                    account(
                        &format!("acct-{i}"),
                        ["codex", "claude", "grok", "antigravity", "opencode"][i % 5],
                        &alias,
                        7,
                        true,
                        &[(Uuid::new_v4(), false)],
                    )
                })
                .collect::<Vec<_>>(),
        )
    };
    let inside = |inner: koru_draw::geometry::Rect, outer: koru_draw::geometry::Rect| {
        inner.x >= outer.x - 0.5
            && inner.y >= outer.y - 0.5
            && inner.x + inner.w <= outer.x + outer.w + 0.5
            && inner.y + inner.h <= outer.y + outer.h + 0.5
    };
    let mut engine = koru_draw::text::TextEngine::new();
    for lang in koru_i18n::Lang::ALL {
        let questions = [
            ("use", use_question(lang, pod, bot, "antigravity", &alias)),
            ("disconnect", disconnect_question(lang, bot, pod)),
            (
                "revoke one",
                revoke_question(lang, pod, &accounts(1), false),
            ),
            (
                "revoke one, changed",
                revoke_question(lang, pod, &accounts(1), true),
            ),
            (
                "revoke several",
                revoke_question(lang, pod, &accounts(5), true),
            ),
        ];
        for (which, dialog) in questions {
            let window = koru_draw::geometry::Rect::new(0., 0., viewport.0, viewport.1);
            let panel = dialog.panel(&mut engine, viewport);
            assert!(inside(panel, window), "{which} {lang:?}: {panel:?}");
            let body = dialog.body_rect(&mut engine, viewport);
            assert!(
                inside(body, panel),
                "{which} {lang:?}: body {body:?} in {panel:?}"
            );

            // Cancel and the answer, each with a label, each painted inside
            // the dialog and apart from the other.
            let answers = dialog.answers(&mut engine, viewport);
            assert_eq!(answers.len(), 2, "{which} {lang:?}");
            assert!(
                answers
                    .iter()
                    .any(|(outcome, ..)| *outcome == Outcome::Cancel)
            );
            assert!(
                answers
                    .iter()
                    .any(|(outcome, ..)| *outcome == Outcome::Confirm)
            );
            for (_, label, rect) in &answers {
                assert!(
                    !label.is_empty() && !label.contains("{}"),
                    "{which} {lang:?}"
                );
                assert!(rect.w >= 24. && rect.h >= 24., "{which} {lang:?}: {rect:?}");
                assert!(
                    inside(*rect, panel),
                    "{which} {lang:?}: {rect:?} in {panel:?}"
                );
                assert!(rect.y >= body.y + body.h, "{which} {lang:?}: over the text");
            }
            assert!(
                answers[0].2.x + answers[0].2.w <= answers[1].2.x
                    || answers[1].2.x + answers[1].2.w <= answers[0].2.x,
                "{which} {lang:?}: the answers overlap"
            );
            // Nothing destructive is what Enter presses.
            assert_eq!(
                dialog.default_action(),
                Some(Outcome::Cancel),
                "{which} {lang:?}"
            );

            // The list of accounts: All, None and a row for each, every one
            // named, inside the dialog and above the answers.
            let rows = dialog.option_controls(&mut engine, viewport);
            assert_eq!(rows.len(), if which == "revoke several" { 7 } else { 0 });
            for (label, _, rect) in &rows {
                assert!(!label.is_empty(), "{which} {lang:?}");
                assert!(
                    inside(*rect, panel),
                    "{which} {lang:?}: row {rect:?} in {panel:?}"
                );
                assert!(
                    answers
                        .iter()
                        .all(|(_, _, answer)| rect.y + rect.h <= answer.y + 0.5),
                    "{which} {lang:?}: a row is painted over the answers"
                );
            }
            // No placeholder is left unfilled anywhere a person reads.
            assert!(!dialog.title().contains("{}") && !dialog.body().contains("{}"));
        }
    }
}
