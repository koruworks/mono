// SPDX-License-Identifier: MPL-2.0

//! Where the stack puts each notice, what replaces what, and when one waits.

use super::*;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Plain,
    Progress,
    Undo(u32),
}

impl Notice for Kind {
    fn same_notice(&self, other: &Self) -> bool {
        matches!((self, other), (Kind::Progress, Kind::Progress))
    }
}

const OVER: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 900.0,
    h: 600.0,
};

fn say(text: &str) -> Toast {
    Toast::new(text.into(), None, Instant::now())
}

fn chips(stack: &NoticeStack<Kind>, engine: &mut TextEngine) -> Vec<(String, Rect)> {
    stack
        .places(engine, OVER, OVER.h)
        .into_iter()
        .map(|(id, floor)| {
            let entry = stack.get(id).unwrap();
            (
                entry.toast.message().to_owned(),
                entry.toast.rect(engine, OVER, floor),
            )
        })
        .collect()
}

/// **The point of the stack.** Three notices up together are three chips,
/// newest at the bottom, none drawn over another.
#[test]
fn notices_stack_newest_at_the_bottom_without_overlapping() {
    let mut engine = TextEngine::new();
    let mut stack = NoticeStack::new();
    stack.push(say("first"), Kind::Plain);
    stack.push(say("second"), Kind::Plain);
    stack.push(say("third"), Kind::Plain);
    let chips = chips(&stack, &mut engine);
    let order: Vec<&str> = chips.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(
        order,
        ["third", "second", "first"],
        "newest first, at the bottom"
    );
    for pair in chips.windows(2) {
        let (below, above) = (pair[0].1, pair[1].1);
        assert!(
            above.y + above.h + STACK_GAP <= below.y + 0.01,
            "{above:?} overlaps {below:?}"
        );
    }
    assert_eq!(
        chips[0].1.y + chips[0].1.h,
        OVER.h - toast::MARGIN,
        "the newest sits where a single toast always sat"
    );
}

/// At most three show; a fourth waits, and its hold does not run while it
/// waits.
#[test]
fn a_fourth_notice_waits_until_one_goes() {
    let mut engine = TextEngine::new();
    let mut stack = NoticeStack::new();
    let first = stack.push(say("first"), Kind::Plain);
    for text in ["second", "third", "fourth"] {
        stack.push(say(text), Kind::Plain);
    }
    assert_eq!(stack.visible().len(), VISIBLE);
    assert!(
        stack.rect_of(&mut engine, OVER, OVER.h, first).is_none(),
        "the oldest waits off screen"
    );
    // Long after every hold would have run out, a tick drops the three on
    // screen; the one that waited is fresh.
    let later = Instant::now() + Duration::from_secs(60);
    assert!(stack.tick(later));
    assert_eq!(stack.len(), 1);
    assert_eq!(stack.newest().unwrap().id(), first);
    assert_eq!(stack.newest().unwrap().toast.alpha(later), Some(1.0));
}

/// The same notice replaces itself where it stands: progress becoming its
/// result does not stack a second chip.
#[test]
fn the_same_notice_replaces_in_place() {
    let mut stack = NoticeStack::new();
    let progress = stack.push(
        say("Importing").with_progress(crate::ProgressMode::Indeterminate),
        Kind::Progress,
    );
    stack.push(say("Moved to Trash"), Kind::Undo(1));
    let again = stack.push(say("Imported 3 files"), Kind::Progress);
    assert_eq!(again, progress, "the same handle");
    assert_eq!(stack.len(), 2);
    assert_eq!(
        stack.iter().next().unwrap().toast.message(),
        "Imported 3 files"
    );
    // The same sentence about the same thing is one notice too; a different
    // payload with the same sentence is not.
    stack.push(say("Moved to Trash"), Kind::Undo(1));
    assert_eq!(stack.len(), 2);
    stack.push(say("Moved to Trash"), Kind::Undo(2));
    assert_eq!(stack.len(), 3);
}

/// A press reports which notice and what, for each chip where it is drawn;
/// a press on none of them is the surface's.
#[test]
fn a_press_names_the_notice_it_landed_on() {
    let mut engine = TextEngine::new();
    let mut stack = NoticeStack::new();
    let undo = stack.push(
        Toast::new("Moved to Trash".into(), Some("Undo"), Instant::now()),
        Kind::Undo(7),
    );
    let plain = stack.push(say("Saved"), Kind::Plain);
    let at = stack.floor_of(&mut engine, OVER, OVER.h, undo).unwrap();
    let action = stack
        .get(undo)
        .unwrap()
        .toast
        .action_rect(&mut engine, OVER, at)
        .unwrap();
    let (x, y) = action.centre();
    assert_eq!(
        stack.mouse_down(&mut engine, OVER, OVER.h, x, y),
        Some(Press {
            id: undo,
            outcome: Outcome::Action,
            line: None
        })
    );
    let chip = stack.rect_of(&mut engine, OVER, OVER.h, plain).unwrap();
    let pressed = stack
        .mouse_down(&mut engine, OVER, OVER.h, chip.x + 4.0, chip.y + 4.0)
        .unwrap();
    assert_eq!((pressed.id, pressed.outcome), (plain, Outcome::Miss));
    assert_eq!(stack.mouse_down(&mut engine, OVER, OVER.h, 5.0, 5.0), None);
}

/// Too many waiting drops the oldest report that would have faded anyway,
/// never a running operation.
#[test]
fn overflow_drops_the_oldest_report_and_keeps_progress() {
    let mut stack = NoticeStack::new();
    stack.push(
        say("Importing").with_progress(crate::ProgressMode::Indeterminate),
        Kind::Progress,
    );
    for n in 0..10 {
        stack.push(say(&format!("report {n}")), Kind::Plain);
    }
    assert_eq!(stack.len(), VISIBLE + WAITING);
    assert!(stack.any(|kind| *kind == Kind::Progress));
    assert_eq!(stack.newest().unwrap().toast.message(), "report 9");
}

/// News is what was said last, not what is showing: a newer notice fading
/// does not make the older one news again, and a progress stage is not news.
#[test]
fn news_is_the_last_thing_said_and_outlives_its_chip() {
    let mut stack = NoticeStack::new();
    assert_eq!(stack.news(), None);
    stack.push(say("Moved to Trash"), Kind::Undo(1));
    stack.push(
        say("Importing").with_progress(crate::ProgressMode::Indeterminate),
        Kind::Progress,
    );
    assert_eq!(stack.news(), Some("Moved to Trash"), "a stage is not news");
    stack.push(say("Saved"), Kind::Plain);
    stack.tick(Instant::now() + Duration::from_secs(60));
    assert_eq!(stack.news(), Some("Saved"), "kept after its chip went");
}
