// SPDX-License-Identifier: MPL-2.0

use koru_i18n::{Key as Words, Lang, t};

use super::*;

fn page() -> BotPage {
    BotPage {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        document: koru_ai_core::DocumentId::new(),
    }
}

fn save(setup: &mut Setup, bot: BotId) -> bool {
    setup.save(bot, page(), "Scout".into(), "before".into(), "after".into())
}

/// A setup on offer: not ended on this install, its Role page read as
/// empty.
fn offered() -> Setup {
    let mut setup = Setup::default();
    setup.tell(false);
    assert!(setup.read_role(BotId::mint(), page()));
    let read = setup.take_read().expect("a read");
    assert!(setup.role_read(read.serial, Some(true)));
    setup
}

/// **Nothing shows until the window has said** whether the setup ended
/// **and the Role page has read as empty**: a tab made before either is
/// known never flashes it, and an ended setup reads nothing.
#[test]
fn nothing_shows_until_the_window_has_said_and_the_role_is_read() {
    let bot = BotId::mint();
    let mut setup = Setup::default();
    assert!(!setup.active());
    assert!(!setup.read_role(bot, page()), "not told: nothing is read");
    assert!(setup.tell(true));
    assert!(!setup.active(), "ended on this install");
    assert!(!setup.read_role(bot, page()), "ended: nothing is read");
    assert!(setup.tell(false));
    assert!(!setup.tell(false), "said twice, changes once");
    assert!(!setup.active(), "the Role page is not read yet");
    assert!(setup.read_role(bot, page()));
    assert!(!setup.read_role(bot, page()), "asked once");
    assert!(!setup.active(), "still reading");
    let read = setup.take_read().expect("one read");
    assert!(setup.take_read().is_none());
    assert!(
        !setup.role_read(read.serial + 1, Some(true)),
        "not this read"
    );
    assert!(setup.role_read(read.serial, Some(true)));
    assert!(setup.active());
    assert!(!setup.role_read(read.serial, Some(false)), "answered once");
}

/// **A Role a person already wrote is never the setup's**: read as
/// written, the setup does not show and Save does nothing, whatever is
/// typed. A read that is pending or failed is not taken for empty either;
/// a failed one is asked again when the tab is shown again.
#[test]
fn a_written_pending_or_failed_role_offers_no_setup_and_no_save() {
    let bot = BotId::mint();
    for answer in [Some(false), None] {
        let mut setup = Setup::default();
        setup.tell(false);
        setup.edit("A role typed before anything is known.");
        assert!(!setup.can_save(), "not read yet");
        assert!(!save(&mut setup, bot));
        assert!(setup.read_role(bot, page()));
        assert!(!setup.can_save(), "pending");
        assert!(!save(&mut setup, bot));
        let read = setup.take_read().expect("a read");
        assert!(setup.role_read(read.serial, answer));
        assert!(!setup.active(), "{answer:?}: no setup");
        assert!(!setup.can_save(), "{answer:?}: no save");
        assert!(!save(&mut setup, bot));
        assert!(setup.take_write().is_none(), "{answer:?}: nothing written");
        match answer {
            Some(_) => {
                assert_eq!(setup.role_known(), RoleKnown::Written);
                assert!(!setup.retry_role_read(), "known: not asked again");
                assert!(!setup.read_role(bot, page()));
            }
            None => {
                assert_eq!(setup.role_known(), RoleKnown::Failed);
                assert!(!setup.read_role(bot, page()), "not in a loop");
                assert!(setup.retry_role_read());
                assert!(setup.read_role(bot, page()), "asked again when shown");
            }
        }
    }
}

/// **Save writes the Role once, into a page still empty, and ends the
/// setup**: one write per press, none while one is on its way, and the
/// setup is over for good once the Store took it. A worker that finds the
/// page written meanwhile writes nothing, and the setup no longer shows.
#[test]
fn save_writes_the_role_once_and_ends_the_setup() {
    let bot = BotId::mint();
    let mut setup = offered();
    assert!(!setup.can_save(), "nothing typed");
    assert!(!save(&mut setup, bot));
    assert!(setup.edit("  \n "));
    assert!(!setup.can_save(), "spaces are not a role");

    assert!(setup.edit("Review my specs."));
    assert!(save(&mut setup, bot));
    assert_eq!(setup.role_save(), RoleSave::Saving);
    let write = setup.take_write().expect("one write");
    assert_eq!(write.markdown, "Review my specs.");
    assert_eq!(write.bot, bot);
    assert!(write.only_if_blank, "never over a Role somebody wrote");
    assert!(setup.take_write().is_none(), "taken once");
    assert!(!save(&mut setup, bot), "a second press sends nothing");
    assert!(!setup.cancel(), "Cancel waits for the write's answer");
    assert!(setup.active(), "still showing while it saves");

    assert!(!setup.written(write.serial + 1, true), "not this write");
    assert!(setup.written(write.serial, true));
    assert!(!setup.active(), "saved: the setup is over");
    assert!(setup.take_ended(), "for the window's book");
    assert!(!setup.take_ended(), "told once");
    assert!(!setup.written(write.serial, true), "answered once");
    assert!(!setup.tell(true), "the book says what is already so");

    let mut raced = offered();
    raced.edit("Keep a digest.");
    assert!(save(&mut raced, bot));
    let write = raced.take_write().expect("a write");
    assert!(!raced.found_written(write.serial + 1));
    assert!(raced.found_written(write.serial));
    assert_eq!(raced.role_known(), RoleKnown::Written);
    assert_eq!(raced.role_save(), RoleSave::Idle);
    assert!(!raced.active());
    assert!(!raced.can_save());
}

/// **A failed write is said and can be retried**: the setup stays, and the
/// next press is a new write of the same words.
#[test]
fn a_failed_save_is_shown_and_can_be_retried() {
    let bot = BotId::mint();
    let mut setup = offered();
    setup.edit("Keep a digest.");
    assert!(save(&mut setup, bot));
    let first = setup.take_write().expect("a write");
    assert!(setup.written(first.serial, false));
    assert_eq!(setup.role_save(), RoleSave::Failed);
    assert!(setup.active(), "still showing");
    assert!(!setup.take_ended());
    assert!(setup.can_save(), "Retry is offered");

    assert!(save(&mut setup, bot));
    let second = setup.take_write().expect("the retry");
    assert_ne!(second.serial, first.serial);
    assert_eq!(second.markdown, first.markdown);
    assert!(
        !setup.written(first.serial, true),
        "the old answer is stale"
    );
    assert!(setup.written(second.serial, true));
    assert!(!setup.active());
}

/// **Cancel and a first message each end the setup**, for good, and each
/// tells the book once.
#[test]
fn cancel_and_a_first_message_end_the_setup() {
    let mut setup = offered();
    setup.edit("Half a thought");
    assert!(setup.cancel());
    assert!(!setup.active());
    assert!(setup.take_ended());
    assert!(!setup.take_ended(), "told once");
    assert!(!setup.cancel(), "ended once");
    assert!(setup.take_write().is_none(), "nothing written");

    let mut sent = offered();
    assert!(sent.sent());
    assert!(!sent.active());
    assert!(sent.take_ended());
    assert!(!sent.sent(), "already over");

    // A failed save, then Cancel: over, nothing more written.
    let mut failed = offered();
    failed.edit("Keep a digest.");
    let bot = BotId::mint();
    assert!(save(&mut failed, bot));
    let write = failed.take_write().unwrap();
    failed.written(write.serial, false);
    assert!(failed.cancel());
    assert!(!failed.active());
}

/// **The book survives the session file**: what was ended is ended after a
/// write and a read, a Bot opened again is not, a damaged entry costs only
/// itself, and the book stays bounded.
#[test]
fn the_book_round_trips_through_its_line() {
    let (a, b, c) = (BotId::mint(), BotId::mint(), BotId::mint());
    let mut book = SetupBook::default();
    assert_eq!(book.to_storage(), "", "empty writes no line");
    assert!(book.note(a, true));
    assert!(!book.note(a, true), "noted once");
    assert!(book.note(b, true));
    assert!(book.note(b, false), "opened again");
    assert!(!book.note(c, false));

    let line = book.to_storage();
    assert!(!line.contains(['=', '\n', ' ']), "one value of one line");
    let back = SetupBook::parse(&line);
    assert_eq!(back, book);
    assert!(back.contains(a));
    assert!(!back.contains(b));

    let damaged = format!("nonsense,,{line},also-not-an-id");
    assert_eq!(SetupBook::parse(&damaged), book);

    let mut merged = SetupBook::default();
    merged.note(c, true);
    assert!(merged.merge(back));
    assert!(merged.contains(a) && merged.contains(c));

    let mut full = SetupBook::default();
    let first = BotId::mint();
    full.note(first, true);
    for _ in 0..BOOK_LIMIT {
        full.note(BotId::mint(), true);
    }
    assert!(!full.contains(first), "the oldest entry went");
    assert_eq!(SetupBook::parse(&full.to_storage()), full);
}

/// **The process's book is what the session file is written from**, and a
/// restore merges into it.
#[test]
fn the_process_book_is_restored_and_captured() {
    let (here, restored) = (BotId::mint(), BotId::mint());
    assert!(!dismissed(here));
    assert!(note(here, true));
    let mut other = SetupBook::default();
    other.note(restored, true);
    restore(&other.to_storage());
    restore("");
    assert!(dismissed(here), "a restore never forgets");
    assert!(dismissed(restored));
    let line = capture();
    let read = SetupBook::parse(&line);
    assert!(read.contains(here) && read.contains(restored));
    assert!(note(here, false));
    assert!(!dismissed(here));
    note(restored, false);
}

/// **Every word the setup says exists in all eight languages**, and each
/// carries the placeholders its English does.
#[test]
fn every_word_is_in_all_eight_languages() {
    let words = [
        Words::BotsSetupGreeting,
        Words::BotsSetupTitle,
        Words::BotsSetupRoleLabel,
        Words::BotsSetupRolePlaceholder,
        Words::BotsSetupRoleFailed,
        Words::BotsSetupHistoryBefore,
        Words::BotsSetupHistoryAfter,
        Words::BotsSetupSkip,
        Words::BotsSetupSkipMessage,
        Words::BotsSetupRoutinesRequest,
    ];
    for key in words {
        let english = t(Lang::En, key);
        for lang in Lang::ALL {
            let said = t(lang, key);
            assert!(!said.trim().is_empty(), "{key:?} in {}", lang.tag());
            assert_eq!(
                said.matches("{}").count(),
                english.matches("{}").count(),
                "{key:?} in {}",
                lang.tag()
            );
            if lang != Lang::En && english.split_whitespace().count() > 3 {
                assert_ne!(said, english, "{key:?} is English in {}", lang.tag());
            }
        }
    }
}

/// **The Bot speaks for itself** (2026-11-23): it asks one question, and
/// the text area asks for its role in its own voice.
#[test]
fn the_bot_asks_in_its_own_voice() {
    assert_eq!(
        t(Lang::En, Words::BotsSetupGreeting),
        "Hi, I'm {}. What would you like me to do?"
    );
    assert_eq!(
        t(Lang::En, Words::BotsSetupRolePlaceholder),
        "Describe my role, the way you'd brief a person."
    );
}
