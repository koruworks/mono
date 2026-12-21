// SPDX-License-Identifier: MPL-2.0

//! The window's half of inline objects: a chat started from a paragraph,
//! what a chat link says, and where one opens.
//!
//! A pasted `koru://chat/…` link is not an object and keeps its own rules,
//! pinned in `mainview/bots/tests.rs`
//! (`a_chat_link_opens_by_its_label_for_every_combination_of_ai_and_agents`):
//! with Koru AI off and agents on, a link to a Bot's conversation still
//! opens its Bot's tab.

use koru_ai_ui::ChatId;
use koru_core::attributes::chat_object;
use koru_core::node::Node;
use koru_core::schema::Parent;
use koru_core::{DocumentId, WorkspaceId};
use koru_editor::components::entity_picker::NEW_CHAT;
use koru_editor::view_state::ObjectRef;
use koru_editor::{Editing, OpenWhere, Reference};
use koru_features::Features;
use koru_i18n::{Key, t};
use koru_ui::place_chooser::Place;
use koru_workspace::Workspace;
use koru_workspace_host::View;

use crate::bots::link::{Answer, BotsLink, Command, Failure};
use crate::mainview::MainView;
use crate::mainview::harness::*;
use crate::mainview::tab::TabView;

const AI_OFF: Features = Features {
    ai: false,
    ..Features::ALL_ON
};

/// A page in front that the window knows the document and the home of — what
/// a page opened from a workspace has, and the bare fixture does not.
fn on_a_stored_page() -> (MainView, Workspace) {
    let (mut v, w) = on_document();
    let tab = v.tabs_mut().active_mut();
    tab.document = Some(DocumentId::new());
    tab.home = Some(WorkspaceId::new());
    (v, w)
}

/// Put a chat object at the start of a new paragraph of the page in front,
/// and let the page read it.
fn link_a_chat(v: &mut MainView, w: &mut Workspace, chat: ChatId, label: &str) {
    let root = v.document_root().expect("a page in front");
    let row =
        w.ws.insert(Parent::Node(root), Node::paragraph("").unwrap())
            .expect("row");
    w.ws.insert_pill(row, 0, &chat_object(chat.as_uuid(), label, "Chat"))
        .expect("pill");
    let TabView::Leaf(leaf) = v.active_view() else {
        panic!("a page in front");
    };
    leaf.set_viewport(900., 640.);
    View::adopt(leaf, &w.ws);
}

/// How the page in front draws its link to `chat`: the caption, and whether
/// it is dimmed.
fn drawn(v: &mut MainView, chat: ChatId) -> (String, bool) {
    let key = format!("chat:{}", chat.as_uuid());
    let TabView::Leaf(leaf) = v.active_view() else {
        panic!("a page in front");
    };
    Editing::body(leaf)
        .rows
        .iter()
        .flat_map(|row| row.pills.values())
        .find(|info| info.entity.as_deref() == Some(key.as_str()))
        .map(|info| (info.label.clone(), info.dangling))
        .expect("the page draws the link")
}

fn a_listed_chat(id: ChatId, title: &str, private: bool) -> koru_chats_ui::Chat {
    koru_chats_ui::Chat {
        id,
        title: title.into(),
        private,
        current_model: koru_ai_core::ModelSelection {
            provider: koru_ai_core::AiProviderId::parse("openai").unwrap(),
            requested_model: "gpt-test".into(),
            default_reasoning: koru_ai_core::ReasoningChoice::Default,
        },
        branched_from: None,
        agent_working_folder: None,
        agent_mode: None,
        agent_fast: None,
        pinned_at: None,
        profile_id: None,
        bot: None,
        created_at: koru_ai_core::Timestamp::from_millis(1),
        updated_at: koru_ai_core::Timestamp::from_millis(2),
    }
}

fn list_chats(v: &mut MainView, chats: Vec<koru_chats_ui::Chat>) {
    v.explore
        .chats_mut()
        .take_listing(Ok(koru_chats_ui::Listing {
            chats,
            agents: Vec::new(),
        }));
}

/// The window's label read, over a link this test holds the other end of.
fn labels_link(
    v: &mut MainView,
) -> (
    std::sync::mpsc::Receiver<Command>,
    std::sync::mpsc::SyncSender<Answer>,
) {
    let (link, commands, answers) = BotsLink::test_pair();
    *v.bot_labels_mut() = crate::bots::labels::ChatLabels::with_link(link);
    (commands, answers)
}

/// The chats the window asked the label read about, in order.
fn asked(commands: &std::sync::mpsc::Receiver<Command>) -> Vec<ChatId> {
    commands
        .try_iter()
        .filter_map(|command| match command {
            Command::Label { chat } => Some(chat),
            _ => None,
        })
        .collect()
}

fn chat_tabs_on(v: &MainView, chat: ChatId) -> usize {
    v.panes
        .iter_groups()
        .flat_map(|(_, group)| group.iter_tabs())
        .filter(|tab| tab.view.chat_id() == Some(chat))
        .count()
}

fn said(v: &MainView) -> Option<String> {
    v.toast
        .as_ref()
        .map(|(toast, _)| toast.message().to_owned())
}

fn reason(key: Key) -> Option<String> {
    Some(t(crate::format::lang(), key).to_owned())
}

/// Click the object, or Alt+click it and choose the middle of the cross.
fn follow(v: &mut MainView, w: &Workspace, gesture: &str, chat: ChatId) -> bool {
    match gesture {
        "click" => v.open_object(ObjectRef::Chat(chat.as_uuid()), OpenWhere::SameTab),
        "alt+click" => {
            v.pointer = (400.0, 300.0);
            let TabView::Leaf(leaf) = v.active_view() else {
                panic!("a page in front");
            };
            leaf.view_mut().wants_place_chooser = Some(Reference::ChatObject(chat.as_uuid()));
            assert!(v.drain_place_chooser(), "the ask opened the chooser");
            v.choose_place(&w.ws, Place::Middle)
        }
        _ => unreachable!(),
    }
}

// ------------------------------------------------ a chat from a paragraph

/// **`/chat` opens a new chat tab in front and writes nothing**: the tab
/// remembers the paragraph, the page keeps the tab it had, and no link is
/// owed until a message has been accepted.
#[test]
fn a_chat_asked_for_from_a_paragraph_opens_in_front_and_writes_nothing() {
    koru_features::testing::with(Features::ALL_ON, || {
        let (mut v, _w) = on_a_stored_page();
        let tabs = v.tabs().len();
        let page = v.tabs().active_tab().id;
        let node = koru_core::NodeId::new();
        let TabView::Leaf(leaf) = v.active_view() else {
            panic!("a page in front");
        };
        leaf.view_mut().wants_chat = Some((node, "Pricing is too low".into()));

        assert!(v.maintain_object_links());

        assert_eq!(v.tabs().len(), tabs + 1, "a new tab");
        let TabView::AiChat(chat) = &v.tabs().active_tab().view else {
            panic!("the chat is in front");
        };
        assert!(chat.holds_origin(), "it remembers the paragraph");
        assert!(v.tabs().iter().any(|tab| tab.id == page), "the page stays");
        assert!(v.pending_chat_origin_pills.is_empty(), "nothing is owed");
        assert_eq!(v.history.len(), 1, "Back returns to the page");

        // Asked once: the next pass starts nothing more.
        assert!(!v.maintain_object_links());
        assert_eq!(v.tabs().len(), tabs + 1);
    });
}

/// With Koru AI off nothing opens, and the ask is not left standing for the
/// moment it is switched on.
#[test]
fn with_koru_ai_off_a_chat_is_not_started() {
    koru_features::testing::with(AI_OFF, || {
        let (mut v, _w) = on_a_stored_page();
        let tabs = v.tabs().len();
        let TabView::Leaf(leaf) = v.active_view() else {
            panic!("a page in front");
        };
        leaf.view_mut().wants_chat = Some((koru_core::NodeId::new(), "Pricing".into()));

        assert!(!v.maintain_object_links());

        assert_eq!(v.tabs().len(), tabs);
        let TabView::Leaf(leaf) = v.active_view() else {
            panic!("the page is still in front");
        };
        assert!(leaf.view_mut().wants_chat.is_none(), "drained");
    });
}

// ------------------------------------------------------- the `@` picker

/// **The picker is fed *New chat* and this window's chats**: a private chat
/// and a chat with no title are not offered, the chats stay out until
/// something is typed, and with Koru AI off neither section is fed.
#[test]
fn the_picker_is_fed_new_chat_and_the_windows_chats() {
    koru_features::testing::with(Features::ALL_ON, || {
        let (mut v, _w) = on_a_stored_page();
        let (open, secret, untitled) = (ChatId::new(), ChatId::new(), ChatId::new());
        list_chats(
            &mut v,
            vec![
                a_listed_chat(open, "Pricing review", false),
                a_listed_chat(secret, "Salary talk", true),
                a_listed_chat(untitled, "  ", false),
            ],
        );

        let (new_chat, chats) = v.chat_picker_sections();

        let new_chat = new_chat.expect("a chat can be started from this page");
        assert_eq!(new_chat.role, NEW_CHAT);
        assert!(new_chat.show_when_empty);
        assert_eq!(new_chat.choices.len(), 1);
        assert_eq!(
            new_chat.choices[0].title,
            t(crate::format::lang(), Key::ChatsNew)
        );
        let chats = chats.expect("the chats section");
        assert_eq!(chats.role, koru_core::attributes::ROLE_CHAT);
        assert!(!chats.show_when_empty, "out until typed text asks for one");
        let offered: Vec<(&str, &str)> = chats
            .choices
            .iter()
            .map(|choice| (choice.id.as_str(), choice.title.as_str()))
            .collect();
        assert_eq!(
            offered,
            [(open.as_uuid().to_string().as_str(), "Pricing review")]
        );
    });
    koru_features::testing::with(AI_OFF, || {
        let (mut v, _w) = on_a_stored_page();
        list_chats(&mut v, vec![a_listed_chat(ChatId::new(), "Pricing", false)]);
        assert_eq!(v.chat_picker_sections(), (None, None));
    });
}

/// A page the window cannot place — no document, as a draft has none — is
/// not offered *New chat*, since the link would have nowhere to be written;
/// its chats can still be linked.
#[test]
fn new_chat_is_not_offered_where_a_link_could_not_be_written() {
    koru_features::testing::with(Features::ALL_ON, || {
        let (mut v, _w) = on_document();
        v.tabs_mut().active_mut().document = None;
        let (new_chat, chats) = v.chat_picker_sections();
        assert_eq!(new_chat, None);
        assert!(chats.is_some());
    });
}

// ------------------------------------------------------ what a link says

/// **A link to a chat this window lists wears the chat's current title**,
/// and follows a rename; nothing is asked about a chat the list holds.
#[test]
fn a_link_to_a_listed_chat_wears_its_current_title() {
    koru_features::testing::with(Features::ALL_ON, || {
        let (mut v, mut w) = on_document();
        let (commands, _answers) = labels_link(&mut v);
        let chat = ChatId::new();
        link_a_chat(&mut v, &mut w, chat, "Is this priced right?");
        assert_eq!(drawn(&mut v, chat), ("Is this priced right?".into(), false));

        list_chats(&mut v, vec![a_listed_chat(chat, "Pricing review", false)]);
        v.maintain_object_links();
        assert!(v.object_links_want_chats(), "the page needs the list");
        assert!(v.push_object_pills());
        assert_eq!(drawn(&mut v, chat), ("Pricing review".into(), false));
        assert!(!v.push_object_pills(), "nothing moved, nothing repaints");

        list_chats(
            &mut v,
            vec![a_listed_chat(chat, "Pricing, round two", false)],
        );
        v.maintain_object_links();
        assert!(v.push_object_pills());
        assert_eq!(drawn(&mut v, chat), ("Pricing, round two".into(), false));
        assert!(asked(&commands).is_empty());
    });
}

/// **Absence from the list is not an answer.** Before the list has loaded
/// nothing is asked and the stored label is drawn. Once it has, a chat it
/// lacks is asked about once: found (another profile's) keeps the stored
/// label, drawn normally; *not found* dims it; a read that failed says
/// nothing, and none of them is asked about twice.
#[test]
fn a_link_to_a_chat_the_list_lacks_is_asked_about_once_and_dims_only_when_missing() {
    koru_features::testing::with(Features::ALL_ON, || {
        for (answer, dimmed) in [
            (Ok(None), false),
            (Err(Failure::Refused("not_found".into())), true),
            (Err(Failure::lost()), false),
        ] {
            let case = format!("{answer:?}");
            let (mut v, mut w) = on_document();
            let (commands, answers) = labels_link(&mut v);
            let chat = ChatId::new();
            link_a_chat(&mut v, &mut w, chat, "Is this priced right?");

            v.maintain_object_links();
            v.push_object_pills();
            assert!(
                asked(&commands).is_empty(),
                "{case}: the list has not loaded"
            );

            list_chats(&mut v, Vec::new());
            v.maintain_object_links();
            assert!(!v.push_object_pills(), "{case}: not heard yet");
            assert_eq!(asked(&commands), [chat], "{case}");
            assert_eq!(
                drawn(&mut v, chat),
                ("Is this priced right?".into(), false),
                "{case}: never drawn broken while the window asks"
            );

            answers
                .send(Answer::Labelled {
                    chat,
                    result: answer,
                })
                .unwrap();
            v.place_opening_tabs();
            v.maintain_object_links();
            assert_eq!(v.push_object_pills(), dimmed, "{case}");
            assert_eq!(
                drawn(&mut v, chat),
                ("Is this priced right?".into(), dimmed),
                "{case}"
            );
            v.maintain_object_links();
            v.push_object_pills();
            assert!(asked(&commands).is_empty(), "{case}: asked once");
        }
    });
}

/// With Koru AI off the window says nothing about a chat and asks nothing:
/// the link draws the label stored in the page.
#[test]
fn with_koru_ai_off_a_link_is_drawn_from_the_page_and_nothing_is_asked() {
    koru_features::testing::with(AI_OFF, || {
        let (mut v, mut w) = on_document();
        let (commands, _answers) = labels_link(&mut v);
        let chat = ChatId::new();
        link_a_chat(&mut v, &mut w, chat, "Is this priced right?");
        list_chats(&mut v, Vec::new());

        v.maintain_object_links();
        assert!(!v.object_links_want_chats());
        assert!(!v.push_object_pills());

        assert_eq!(drawn(&mut v, chat), ("Is this priced right?".into(), false));
        assert!(asked(&commands).is_empty());
    });
}

// ------------------------------------------------------------ opening one

/// **With Koru AI off a chat object says why it does not open** — by a click
/// and from the place chooser alike — and opens nothing, asks nothing.
#[test]
fn with_koru_ai_off_a_chat_object_says_why_and_opens_nothing() {
    for gesture in ["click", "alt+click"] {
        koru_features::testing::with(AI_OFF, || {
            let (mut v, w) = on_document();
            let (commands, _answers) = labels_link(&mut v);
            let tabs = v.tabs().len();
            let chat = ChatId::new();

            assert!(
                follow(&mut v, &w, gesture, chat),
                "{gesture}: something to show"
            );

            assert_eq!(said(&v), reason(Key::ObjectChatNeedsAi), "{gesture}");
            assert_eq!(v.tabs().len(), tabs, "{gesture}");
            assert_eq!(chat_tabs_on(&v, chat), 0, "{gesture}");
            assert!(asked(&commands).is_empty(), "{gesture}");
        });
    }
}

/// **A chat this device does not have says so and opens no tab.** Nothing
/// is shown while the window asks; the answer *not found* is the reason
/// line, and the link on the page dims with it.
#[test]
fn a_chat_this_device_does_not_have_says_so_and_opens_no_tab() {
    for gesture in ["click", "alt+click"] {
        koru_features::testing::with(Features::ALL_ON, || {
            let (mut v, w) = on_document();
            let (commands, answers) = labels_link(&mut v);
            let tabs = v.tabs().len();
            let chat = ChatId::new();

            // The chooser closing is itself something to repaint; the click
            // has nothing to show while the window asks.
            let shown = follow(&mut v, &w, gesture, chat);
            assert_eq!(shown, gesture == "alt+click", "{gesture}: held");
            assert_eq!(asked(&commands), [chat], "{gesture}");
            assert_eq!(v.tabs().len(), tabs, "{gesture}: nothing while it asks");
            assert_eq!(said(&v), None, "{gesture}");

            answers
                .send(Answer::Labelled {
                    chat,
                    result: Err(Failure::Refused("not_found".into())),
                })
                .unwrap();
            assert!(v.place_opening_tabs(), "{gesture}");

            assert_eq!(said(&v), reason(Key::ObjectChatElsewhere), "{gesture}");
            assert_eq!(v.tabs().len(), tabs, "{gesture}: no tab");
            assert_eq!(chat_tabs_on(&v, chat), 0, "{gesture}");
            // Answered once: a later pass opens and says nothing more.
            v.toast = None;
            v.place_opening_tabs();
            assert_eq!(said(&v), None, "{gesture}");
        });
    }
}

/// **A chat the list lacks and the device has opens once the read says so**
/// — another profile's, which the chat view hands to its own window — and a
/// read that did not answer opens it too, so the chat tab can say what it
/// says about a service that is not answering.
#[test]
fn a_held_chat_object_opens_when_the_chat_is_found_or_the_read_fails() {
    for answer in [Ok(None), Err(Failure::lost())] {
        koru_features::testing::with(Features::ALL_ON, || {
            let case = format!("{answer:?}");
            let (mut v, _w) = on_document();
            let (_commands, answers) = labels_link(&mut v);
            let tabs = v.tabs().len();
            let chat = ChatId::new();

            assert!(!v.open_object(ObjectRef::Chat(chat.as_uuid()), OpenWhere::BackgroundTab));
            answers
                .send(Answer::Labelled {
                    chat,
                    result: answer,
                })
                .unwrap();
            assert!(v.place_opening_tabs(), "{case}");

            assert_eq!(chat_tabs_on(&v, chat), 1, "{case}");
            assert_eq!(
                v.tabs().len(),
                tabs + 1,
                "{case}: by the door it was asked by"
            );
            assert_eq!(said(&v), None, "{case}");
        });
    }
}

/// **A chat this window lists, or one a tab already shows, opens at once**
/// and asks nothing; so does any chat when there is nothing to ask through.
#[test]
fn a_known_chat_object_opens_at_once() {
    koru_features::testing::with(Features::ALL_ON, || {
        // Listed.
        let (mut v, _w) = on_document();
        let (commands, _answers) = labels_link(&mut v);
        let chat = ChatId::new();
        list_chats(&mut v, vec![a_listed_chat(chat, "Pricing review", false)]);
        assert!(v.open_object(ObjectRef::Chat(chat.as_uuid()), OpenWhere::NewTab));
        assert_eq!(chat_tabs_on(&v, chat), 1);
        // Already in a tab: focused, not doubled.
        assert!(v.open_object(ObjectRef::Chat(chat.as_uuid()), OpenWhere::NewTab));
        assert_eq!(chat_tabs_on(&v, chat), 1);
        assert!(asked(&commands).is_empty());

        // No way to ask: it opens as a link does.
        let (mut v, _w) = on_document();
        let unknown = ChatId::new();
        assert!(v.open_object(ObjectRef::Chat(unknown.as_uuid()), OpenWhere::NewTab));
        assert_eq!(chat_tabs_on(&v, unknown), 1);
    });
}
