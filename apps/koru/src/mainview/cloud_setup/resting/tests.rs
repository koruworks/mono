// SPDX-License-Identifier: MPL-2.0
use super::*;

fn pod(status: &str, bots: &[Uuid]) -> BotPod {
    BotPod {
        id: "00000000-0000-4000-8000-000000000001".into(),
        bots: bots.iter().map(Uuid::to_string).collect(),
        status: status.into(),
        ..Default::default()
    }
}

#[test]
fn a_bot_on_a_pod_that_is_not_running_is_left_alone_until_the_listing_says_otherwise() {
    let bot = Uuid::from_u128(7);
    let other = Uuid::from_u128(8);
    let mut resting = Resting::default();

    // Nothing is known: the helper is started as it always was.
    assert!(!resting.holds(bot, &[]));

    // The helper was told the Pod sleeps (8) or is waking (9). Until a
    // listing arrives, it is not started again.
    for code in [8, 9] {
        let mut resting = Resting::default();
        resting.ended(bot, Some(code));
        assert!(resting.holds(bot, &[]));
        assert!(resting.holds(bot, &[pod("online", &[other])]));
        assert!(!resting.holds(other, &[]));
    }

    // Any other way a helper ends keeps the reconnect schedule it had.
    for code in [Some(0), Some(2), Some(3), Some(7), Some(75), None] {
        let mut resting = Resting::default();
        resting.ended(bot, code);
        assert!(!resting.holds(bot, &[]), "{code:?}");
    }

    // A listing that shows the Pod asleep or waking holds the Bot without
    // any helper having asked.
    assert!(resting.holds(bot, &[pod("sleeping", &[bot])]));
    assert!(resting.holds(bot, &[pod("waking", &[bot])]));
    // A listing that could not be read does not let go of it.
    assert!(resting.holds(bot, &[]));
    assert_eq!(resting.bots().collect::<Vec<_>>(), vec![bot]);

    // The Pod reads as running again, or as anything else: the helper may
    // be started, and the Bot is no longer shown as waiting for its Pod.
    for status in ["online", "full", "held", "offline", "unavailable"] {
        let mut resting = Resting::default();
        resting.ended(bot, Some(8));
        assert!(!resting.holds(bot, &[pod(status, &[bot])]), "{status}");
        assert!(!resting.holds(bot, &[]), "{status}");
        assert_eq!(resting.bots().count(), 0);
    }

    // A Bot that came home is forgotten.
    resting.retain(|_| false);
    assert!(!resting.holds(bot, &[]));
}
