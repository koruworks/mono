// SPDX-License-Identifier: MPL-2.0

//! The quick setup in a Bot's empty main conversation (QUESTIONS O155,
//! simplified 2026-11-23): when it shows, that it is no part of the
//! conversation, what Save writes, how it ends, and what a keyboard and a
//! screen reader get.

use winit::keyboard::NamedKey;

use super::*;
use crate::bots::onboard::{RoleSave, SetupBook};
use crate::bots::view::onboard as ui;

/// A Bot tab in front, its Bot read, its main conversation read and empty,
/// told that its setup is not over on this install, and laid out.
fn shown(bot: Bot) -> Fixture {
    let mut f = offered(bot);
    if let Some(read) = f.view.take_role_read() {
        assert_eq!(read.page, f.bot.config.role, "the Bot's own Role page");
        assert!(f.view.role_read(read.serial, Some(true)));
    }
    f.view.settle_setup();
    f
}

/// The same tab told that its setup is on offer, its Role page not read
/// yet: the read it asks for is still with the window.
fn offered(bot: Bot) -> Fixture {
    let mut f = opened_on_main(bot);
    f.view.tell_setup(false);
    f.view.settle_setup();
    f
}

/// The same tab before the window has said anything about its setup.
fn opened_on_main(bot: Bot) -> Fixture {
    let mut f = fixture();
    f.bot = bot;
    f.view.bot = Some(f.bot.id);
    f.view.chat = f.bot.main_chat;
    f.view.shown_pass(None);
    let seq = f.asked();
    f.answer(seq, f.bot.id, Ok(f.bot.clone()));
    f.view.set_home_name(Some("Research".into()));
    // Tall enough that the whole setup shows without scrolling.
    f.view.set_viewport(1000.0, 1400.0);
    f.view
        .conversation_mut()
        .expect("the conversation is bound")
        .pretend_read(f.bot.main_chat);
    f.view.settle_setup();
    f
}

fn rect_of(f: &Fixture, key: Key) -> Option<Rect> {
    f.view
        .setup_frame(|frame| frame.node(key).map(|node| node.rect))
        .flatten()
}

fn drawn(f: &Fixture, key: Key) -> bool {
    rect_of(f, key).is_some()
}

/// A press where the control is, entered as the window enters it: through
/// the tab, to the chat, and back as the press the chat hands over.
fn press(f: &mut Fixture, key: Key) -> bool {
    f.view.settle_setup();
    let rect = rect_of(f, key).expect("the control is shown");
    let mut ws = koru_core::schema::WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t")
        .expect("a document");
    let pressed = View::mouse_down(
        &mut f.view,
        &mut ws,
        rect.x + rect.w * 0.5,
        rect.y + rect.h * 0.5,
        false,
    );
    View::mouse_up(&mut f.view, &mut ws);
    f.view.settle_setup();
    f.publishable("after a press on the setup");
    pressed
}

fn words(f: &Fixture, key: Words) -> String {
    koru_i18n::fill(t(f.view.lang, key), &["Scout"])
}

fn setup_controls(f: &Fixture) -> Vec<Control> {
    every_control(f.view.controls())
        .into_iter()
        .filter(|control| ui::is_setup_key(control.key))
        .collect()
}

fn control(f: &Fixture, key: Key) -> Control {
    setup_controls(f)
        .into_iter()
        .find(|control| control.key == key)
        .unwrap_or_else(|| panic!("{key:?} is not published"))
}

/// A window short enough that the setup overflows its room.
const SHORT: f32 = 300.0;

/// **The greeting and the text area show in a Bot's empty main
/// conversation** (2026-11-23: nothing else — no steps, no examples, no
/// second step; the Routines are asked about in the Bot's first reply,
/// 2026-12-03), and nowhere else: not before the window has said, not
/// once the setup is over on this install, not on a conversation that
/// holds something, not on another conversation of the Bot, not on an
/// archived Bot, not under the settings, and never in an ordinary chat.
#[test]
fn the_greeting_and_the_text_area_show_in_an_empty_main_conversation_only() {
    let f = shown(unpaused());
    assert!(f.view.setup_shown());
    for key in [
        ui::SETUP,
        ui::GREETING,
        ui::ROLE_FIELD,
        ui::SAVE_ROLE,
        ui::SKIP,
    ] {
        assert!(drawn(&f, key), "{key:?} is drawn");
    }
    assert!(!drawn(&f, ui::ROLE_STATUS), "nothing to say yet");
    assert_eq!(
        published(&f.view, ui::GREETING),
        Some(words(&f, Words::BotsSetupGreeting))
    );
    assert_eq!(
        words(&f, Words::BotsSetupGreeting),
        "Hi, I'm Scout. What would you like me to do?"
    );
    // The text area sits under the greeting's words, not under the face.
    let (greeting, field) = (
        rect_of(&f, ui::GREETING).unwrap(),
        rect_of(&f, ui::ROLE_FIELD).unwrap(),
    );
    assert!(field.y >= greeting.y + greeting.h);
    assert!(
        (field.x - greeting.x).abs() < 0.5,
        "lined up with the words"
    );
    let (save, cancel) = (
        rect_of(&f, ui::SAVE_ROLE).unwrap(),
        rect_of(&f, ui::SKIP).unwrap(),
    );
    assert!(
        save.y >= field.y + field.h && save.x < cancel.x,
        "Save, then Cancel"
    );
    f.publishable("the setup shown");

    // Not before the window has said whether it was ended here.
    let untold = opened_on_main(unpaused());
    assert!(!untold.view.setup_shown());
    assert!(setup_controls(&untold).is_empty());

    // Not once it is over on this install.
    let mut over = opened_on_main(unpaused());
    over.view.tell_setup(true);
    over.view.settle_setup();
    assert!(!over.view.setup_shown());

    // Not on a conversation that already holds something.
    let mut busy = opened_on_main(unpaused());
    busy.view
        .conversation_mut()
        .expect("bound")
        .pretend_reply_running();
    busy.view.tell_setup(false);
    busy.view.settle_setup();
    assert!(!busy.view.setup_shown());
    assert!(!busy.view.take_setup_ended(), "it never showed");

    // Not on another of the Bot's conversations.
    let mut other = shown(unpaused());
    other.view.chat = ChatId::new();
    other.view.settle_setup();
    assert!(!other.view.setup_shown());

    // Not on an archived Bot, whose history reads and nothing changes.
    let mut archived = unpaused();
    archived.lifecycle = BotLifecycle::Archived;
    let archived = shown(archived);
    assert!(!archived.view.setup_shown());

    // Not under the settings.
    let mut settings = shown(unpaused());
    settings.view.set_settings_open(true);
    settings.view.settle_setup();
    assert!(!settings.view.setup_shown());
    assert!(setup_controls(&settings).is_empty());
    settings.view.set_settings_open(false);
    settings.view.settle_setup();
    assert!(settings.view.setup_shown(), "and back when they close");

    // An ordinary chat asks for no room and gets none.
    let chat = ChatId::new();
    let mut ordinary = AiChatView::new();
    ordinary.pretend_read(chat);
    ordinary.set_area(Rect::new(0.0, 0.0, 800.0, 600.0));
    assert_eq!(ordinary.transcript_is_empty(), Some(true));
    assert_eq!(ordinary.hosted_empty_area(), None);
}

/// **A Role a person already wrote is never replaced, and a Role not yet
/// read is never taken for empty.** The setup is offered only once the
/// Bot's Role page has read as empty: while the read is out, after it
/// failed, and when the page holds something, there is no text area and
/// no Save a press or a client could reach, and nothing is left for the
/// window to write.
#[test]
fn the_setup_is_offered_only_for_an_empty_role_page() {
    use crate::bots::onboard::RoleKnown;
    for answer in [None, Some(None), Some(Some(false))] {
        let mut f = offered(unpaused());
        let read = f
            .view
            .take_role_read()
            .expect("the tab asks about its Role");
        assert!(f.view.take_role_read().is_none(), "once");
        assert_eq!(f.view.setup().role_known(), RoleKnown::Reading);
        if let Some(answer) = answer {
            assert!(f.view.role_read(read.serial, answer));
        }
        f.view.settle_setup();
        assert!(!f.view.setup_shown(), "{answer:?}: no setup");
        assert!(
            setup_controls(&f).is_empty(),
            "{answer:?}: nothing published"
        );
        assert!(
            !f.view.accessibility_set_value(ui::ROLE_FIELD, "A new role"),
            "{answer:?}: no field"
        );
        assert!(
            !f.view.accessibility_action(ui::SAVE_ROLE, true),
            "{answer:?}: no Save"
        );
        assert!(f.view.take_role_write().is_none(), "{answer:?}: no write");
        assert!(
            f.view.take_role_read().is_none(),
            "{answer:?}: not asked twice"
        );
        f.publishable("no setup");
    }

    // A failed read is asked again when the tab is shown again.
    let mut f = offered(unpaused());
    let read = f.view.take_role_read().expect("a read");
    assert!(f.view.role_read(read.serial, None));
    f.view.hidden();
    f.view.settle_setup();
    let again = f.view.take_role_read().expect("asked again");
    assert_ne!(again.serial, read.serial);
    assert!(f.view.role_read(again.serial, Some(true)));
    f.view.settle_setup();
    assert!(f.view.setup_shown(), "an empty Role: the setup, as before");

    // An archived Bot's Role is not even read.
    let mut archived = unpaused();
    archived.lifecycle = BotLifecycle::Archived;
    let mut archived = offered(archived);
    assert!(archived.view.take_role_read().is_none());
}

/// **The setup is no part of the conversation**: the conversation is still
/// read and empty under it, its composer is the ordinary composer and takes
/// typing while the setup shows, and what is typed there is not the
/// setup's.
#[test]
fn the_setup_is_not_in_the_conversation_and_the_composer_still_types() {
    let mut f = shown(unpaused());
    let conversation = f.view.conversation().expect("bound");
    assert_eq!(
        conversation.transcript_is_empty(),
        Some(true),
        "no message was made of the greeting"
    );
    for typed in ["h", "i"] {
        assert!(
            key(&mut f.view, WinitKey::Character(typed.into()), Some(typed)),
            "{typed}: the composer's"
        );
    }
    assert_eq!(
        f.view.conversation_mut().expect("bound").composer_text(),
        "hi"
    );
    assert_eq!(f.view.setup().text(), "", "typed in the composer, not here");
    assert!(f.view.setup_shown(), "typing alone ends nothing");
    assert!(!f.view.take_setup_ended());
    while let Ok(command) = f.commands.try_recv() {
        assert!(
            !matches!(command, Command::Write { .. }),
            "showing the setup wrote something to the Bot service"
        );
    }
}

/// **Save writes the Role once and, once the Store took it, the setup is
/// over; a failure is said and can be retried.** The write is the Bot's
/// own Role page and the typed words; nothing goes to the Bot service.
#[test]
fn save_writes_the_role_once_and_ends_the_setup() {
    let mut f = shown(unpaused());
    assert!(control(&f, ui::SAVE_ROLE).disabled, "nothing typed yet");
    assert!(
        f.view
            .accessibility_set_value(ui::ROLE_FIELD, "Review my specs.")
    );
    f.view.settle_setup();
    assert!(!control(&f, ui::SAVE_ROLE).disabled);

    assert!(press(&mut f, ui::SAVE_ROLE));
    let write = f.view.take_role_write().expect("one write for the window");
    assert_eq!(write.bot, f.bot.id);
    assert_eq!(write.page, f.bot.config.role, "the Bot's own Role page");
    assert_eq!(write.markdown, "Review my specs.");
    assert!(!write.before.is_empty() && !write.after.is_empty());
    assert_eq!(f.view.setup().role_save(), RoleSave::Saving);
    assert_eq!(
        published(&f.view, ui::ROLE_STATUS),
        Some(t(f.view.lang, Words::BotsSaving).to_owned())
    );
    assert!(
        control(&f, ui::SAVE_ROLE).disabled,
        "pending: no second write"
    );
    assert!(
        control(&f, ui::SKIP).disabled,
        "pending: the write's answer decides"
    );
    press(&mut f, ui::SAVE_ROLE);
    assert!(f.view.take_role_write().is_none(), "written once");
    assert!(
        f.view.maintenance_deadline().is_some(),
        "the tab asks to be woken for the answer"
    );

    // The Store did not take it: said in words, and Save reads Retry.
    assert!(f.view.role_written(write.serial, false));
    f.view.settle_setup();
    assert!(f.view.setup_shown());
    assert_eq!(
        published(&f.view, ui::ROLE_STATUS),
        Some(t(f.view.lang, Words::BotsSetupRoleFailed).to_owned())
    );
    let retry = control(&f, ui::SAVE_ROLE);
    assert_eq!(retry.label, t(f.view.lang, Words::BotsRetry));
    assert!(!retry.disabled);
    assert!(!control(&f, ui::SKIP).disabled);

    assert!(press(&mut f, ui::SAVE_ROLE));
    let again = f.view.take_role_write().expect("the retry");
    assert_ne!(again.serial, write.serial);
    assert_eq!(again.markdown, write.markdown);
    assert!(f.view.role_written(again.serial, true));
    f.view.settle_setup();
    assert!(!f.view.setup_shown(), "saved: the setup is over");
    assert!(f.view.take_setup_ended(), "for good, in the window's book");
    assert!(setup_controls(&f).is_empty());
    // Never a Bot command: the Role is a page, written over the Store.
    while let Ok(command) = f.commands.try_recv() {
        assert!(
            !matches!(command, Command::Write { .. }),
            "saving the Role sent the Bot service a write"
        );
    }
}

/// **Cancel and a first message each end the setup**, and what the
/// window's book holds of it survives the session file: the same Bot's tab,
/// made again and told from the book as read back, shows nothing.
#[test]
fn skip_and_a_first_message_end_the_setup_and_it_stays_ended() {
    let mut f = shown(unpaused());
    f.view
        .accessibility_set_value(ui::ROLE_FIELD, "Half a thought");
    assert_eq!(
        control(&f, ui::SKIP).label,
        t(f.view.lang, Words::BotsSetupSkip)
    );
    assert!(press(&mut f, ui::SKIP));
    assert!(f.view.take_setup_ended());
    assert!(!f.view.setup_shown(), "gone at once");
    assert!(setup_controls(&f).is_empty());
    assert!(f.view.take_role_write().is_none(), "nothing written");

    // The book, through its line and back: a restart of the view state.
    let mut book = SetupBook::default();
    assert!(book.note(f.bot.id, true));
    let read_back = SetupBook::parse(&book.to_storage());
    let mut again = opened_on_main(f.bot.clone());
    again.view.tell_setup(read_back.contains(again.bot.id));
    again.view.settle_setup();
    assert!(!again.view.setup_shown(), "ended stays ended");
    assert!(setup_controls(&again).is_empty());

    // A first message: the setup gives way at once, for good.
    let mut f = shown(unpaused());
    f.view
        .conversation_mut()
        .expect("bound")
        .pretend_reply_running();
    assert!(
        f.view.shown_pass(None),
        "the pass sees the conversation move"
    );
    f.view.settle_setup();
    assert!(!f.view.setup_shown());
    assert!(f.view.take_setup_ended());
    assert!(setup_controls(&f).is_empty());
}

/// **Every control of the setup is named and reachable from the keyboard**:
/// `F6` lands on the text area, Tab walks on in the order it is drawn,
/// Enter presses, and Escape gives the keyboard back to the conversation.
#[test]
fn the_keyboard_reaches_every_control_and_escape_gives_it_back() {
    let mut f = shown(unpaused());
    assert_eq!(
        f.view.setup_focus_order(),
        [ui::ROLE_FIELD, ui::SKIP],
        "the order it is drawn in; Save waits for words"
    );
    for control in setup_controls(&f) {
        assert!(
            !control.label.trim().is_empty(),
            "{:?} has no name",
            control.key
        );
    }
    assert_eq!(control(&f, ui::ROLE_FIELD).role, ControlRole::TextInput);
    assert_eq!(
        control(&f, ui::ROLE_FIELD).label,
        words(&f, Words::BotsSetupRoleLabel)
    );

    assert!(f.view.focus_header(), "F6 enters the first drawn control");
    assert_eq!(f.view.focus(), Some(ui::ROLE_FIELD));
    assert!(key(&mut f.view, WinitKey::Character("a".into()), Some("a")));
    assert_eq!(f.view.setup().text(), "a", "typing is the text area's");
    assert_eq!(
        f.view.conversation_mut().expect("bound").composer_text(),
        ""
    );
    f.view.settle_setup();
    assert_eq!(
        f.view.setup_focus_order(),
        [ui::ROLE_FIELD, ui::SAVE_ROLE, ui::SKIP],
        "words: Save joins the walk"
    );
    assert!(key(&mut f.view, named(NamedKey::Tab), None));
    assert_eq!(f.view.focus(), Some(ui::SAVE_ROLE));
    f.view.settle_setup();
    assert!(control(&f, ui::SAVE_ROLE).focused, "the published focus");

    assert!(key(&mut f.view, named(NamedKey::Escape), None));
    assert_eq!(f.view.focus(), None, "Escape gives the keyboard back");
    assert!(key(&mut f.view, WinitKey::Character("b".into()), Some("b")));
    assert_eq!(
        f.view.conversation_mut().expect("bound").composer_text(),
        "b",
        "and typing is the composer's again"
    );
    assert_eq!(f.view.setup().text(), "a");

    // Enter on Cancel ends it.
    assert!(f.view.accessibility_action(ui::SKIP, false));
    assert!(key(&mut f.view, named(NamedKey::Enter), None));
    f.view.settle_setup();
    assert!(!f.view.setup_shown());
    assert!(f.view.take_setup_ended());
}

/// **A client's click and its text are a person's**: a click on a control
/// does what a press does, an inert one does nothing, and one that is not
/// drawn is refused.
#[test]
fn an_assistive_technology_drives_the_setup() {
    let mut f = shown(unpaused());
    assert!(
        !f.view.accessibility_action(ui::SAVE_ROLE, true),
        "inert while there are no words"
    );
    assert!(f.view.take_role_write().is_none());
    assert!(
        !f.view.accessibility_action(ui::ROLE_STATUS, true),
        "not drawn"
    );
    assert!(
        !f.view.accessibility_set_value(ui::SKIP, "x"),
        "not a field"
    );
    assert!(
        f.view
            .accessibility_set_value(ui::ROLE_FIELD, "Keep a digest.")
    );
    f.view.settle_setup();
    assert!(f.view.accessibility_action(ui::SAVE_ROLE, true));
    let write = f.view.take_role_write().expect("a write");
    assert_eq!(write.markdown, "Keep a digest.");
    f.view.settle_setup();
    assert!(
        !f.view.accessibility_action(ui::SKIP, true),
        "inert while the write is out"
    );
    assert!(f.view.role_written(write.serial, true));
    f.view.settle_setup();
    assert!(
        !f.view.accessibility_set_value(ui::ROLE_FIELD, "late"),
        "the text area left with the setup"
    );
}

/// **Every language fits the room it is given**: nothing the setup draws
/// runs out of the conversation's column, every published control has a
/// name, and the frame reports nothing miscomposed — with nothing said
/// under the text area and with a failure said there. A short room scrolls
/// instead of cutting the setup off.
#[test]
fn the_setup_fits_its_room_in_every_language_and_scrolls_when_short() {
    for lang in Lang::ALL {
        let mut f = shown(unpaused());
        f.view.lang = lang;
        // A narrow column: the longest words have the least room.
        f.view.set_viewport(560.0, 1400.0);
        f.view.settle_setup();
        for failed in [false, true] {
            if failed {
                f.view
                    .accessibility_set_value(ui::ROLE_FIELD, "Keep a digest.");
                f.view.settle_setup();
                assert!(f.view.accessibility_action(ui::SAVE_ROLE, true));
                let write = f.view.take_role_write().expect("a write");
                assert!(f.view.role_written(write.serial, false));
                f.view.settle_setup();
                assert!(drawn(&f, ui::ROLE_STATUS));
            }
            let room = rect_of(&f, ui::SETUP).expect("the setup's room");
            f.view
                .setup_frame(|frame| {
                    assert!(
                        frame.diagnostics.is_empty(),
                        "{} {failed}: {:?}",
                        lang.tag(),
                        frame.diagnostics
                    );
                    for node in frame.nodes.iter().filter(|node| node.key.is_some()) {
                        assert!(
                            node.rect.x >= room.x - 0.5
                                && node.rect.x + node.rect.w <= room.x + room.w + 0.5,
                            "{} {failed}: {} runs out of the room: {:?} in {room:?}",
                            lang.tag(),
                            node.name,
                            node.rect
                        );
                    }
                })
                .expect("the setup shows");
            for control in setup_controls(&f) {
                assert!(!control.label.trim().is_empty(), "{}", lang.tag());
            }
            f.publishable("the setup in every language");
        }
    }

    // A short window: the setup is taller than its room, and the wheel
    // brings the rest of it into view.
    let mut f = shown(unpaused());
    f.view.set_viewport(700.0, SHORT);
    f.view.settle_setup();
    assert!(f.view.setup_shown());
    let (extent, room) = f
        .view
        .setup_frame(|frame| {
            let node = frame.node(ui::SETUP).expect("the viewport");
            (
                node.scroll.map_or(0.0, |(extent, _)| extent),
                node.viewport.unwrap_or(node.rect),
            )
        })
        .expect("the setup shows");
    assert!(extent > room.h, "the setup overflows a short room");
    let middle = (room.x + room.w * 0.5, room.y + room.h * 0.5);
    View::mouse_move(&mut f.view, middle.0, middle.1);
    View::scroll_by(&mut f.view, MouseScrollDelta::LineDelta(0.0, -3.0));
    let scrolled = f
        .view
        .setup_frame(|frame| frame.node(ui::SETUP).and_then(|node| node.scroll))
        .flatten()
        .map_or(0.0, |(_, offset)| offset);
    assert!(scrolled > 0.0, "the wheel scrolls the setup");
    assert!(
        scrolled <= extent - room.h + 0.5,
        "and no further than it goes"
    );
}

/// **Ctrl+Enter saves** (2026-11-23; Cmd+Enter on a Mac), as Save does;
/// Enter alone is a new line in the role.
#[test]
fn ctrl_enter_saves_the_role_and_enter_is_a_new_line() {
    let mut f = shown(unpaused());
    assert!(f.view.accessibility_action(ui::ROLE_FIELD, false));
    for typed in ["H", "i"] {
        key(&mut f.view, WinitKey::Character(typed.into()), Some(typed));
    }
    key(&mut f.view, named(NamedKey::Enter), None);
    assert_eq!(f.view.setup().text(), "Hi\n", "Enter is a new line");
    assert!(f.view.take_role_write().is_none(), "and saves nothing");
    let primary = if cfg!(target_os = "macos") {
        ModifiersState::SUPER
    } else {
        ModifiersState::CONTROL
    };
    let mut ws = koru_core::schema::WorkspaceDoc::create(koru_core::WorkspaceId::new(), "t")
        .expect("a document");
    assert!(View::key(
        &mut f.view,
        &mut ws,
        &named(NamedKey::Enter),
        None,
        primary
    ));
    let write = f.view.take_role_write().expect("Ctrl+Enter saved");
    assert_eq!(write.markdown, "Hi\n");
    assert_eq!(f.view.setup().text(), "Hi\n", "and added no line");
}

/// **Save and Skip both send the first message, and it asks about
/// Routines** (Steven, 2026-12-03, updated 2026-12-06): the role as typed, or
/// that there is none yet, then asking for ideal hourly, daily, or weekly
/// routines for the role and its goals — or clarifying questions if the role
/// or goals aren't clear — with no canned examples. Every language.
#[test]
fn save_and_skip_send_a_first_message_that_asks_about_routines() {
    let request = t(Lang::En, Words::BotsSetupRoutinesRequest);
    assert!(request.contains("hourly") && request.contains("daily") && request.contains("weekly"));
    assert!(request.contains("questions"));
    assert!(!request.contains("daily brief"));
    assert_eq!(
        ui::first_message(Lang::En, Some("  Keep a digest.  ")),
        format!("Keep a digest.\n\n{request}"),
        "Save: the role, then the request"
    );
    for skipped in [None, Some("   ")] {
        assert_eq!(
            ui::first_message(Lang::En, skipped),
            format!("{}\n\n{request}", t(Lang::En, Words::BotsSetupSkipMessage)),
            "Skip, or no words: that there is no role yet"
        );
    }
    for lang in Lang::ALL {
        let message = ui::first_message(lang, None);
        assert!(message.starts_with(t(lang, Words::BotsSetupSkipMessage)));
        assert!(message.ends_with(t(lang, Words::BotsSetupRoutinesRequest)));
    }
}
