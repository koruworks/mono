// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn small_tokens_while_caught_up_reveal_immediately_with_zero_backlog() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();

    assert!(pacer.sync(id, 0, "Answer", t0));
    assert_eq!(pacer.shown(id, 0, "Answer"), "Answer");
    assert!(!pacer.is_pending());

    let t1 = t0 + FRAME;
    assert!(pacer.sync(id, 0, "Answer ready.", t1));
    assert_eq!(pacer.shown(id, 0, "Answer ready."), "Answer ready.");
    assert!(!pacer.is_pending());
}

#[test]
fn large_burst_reveals_first_word_step_immediately_and_glides_to_completion() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();
    let burst = "Here is a longer burst of text that arrived all at once from a fast model and should glide smoothly across frames instead of popping onto the screen in one jump.";

    // Frame 0: immediate initial step (0ms latency), snapped to a word boundary.
    assert!(pacer.sync(id, 0, burst, t0));
    let first = pacer.shown(id, 0, burst);
    assert!(first.len() >= IMMEDIATE_CHARS);
    assert!(first.len() < burst.len());
    assert!(
        burst[first.len()..].starts_with(char::is_whitespace),
        "initial reveal snaps to word boundary: {first:?}"
    );
    assert!(pacer.is_pending());

    // Step 16ms frames: should smoothly advance monotonically and finish well
    // under 1 second.
    let mut prev_len = first.len();
    let mut now = t0;
    let mut frames = 0usize;
    while pacer.is_pending() && frames < 60 {
        now += FRAME;
        frames += 1;
        if pacer.sync(id, 0, burst, now) {
            let shown = pacer.shown(id, 0, burst);
            assert!(shown.len() > prev_len);
            prev_len = shown.len();
        }
    }
    assert!(!pacer.is_pending(), "burst should drain cleanly");
    assert_eq!(pacer.shown(id, 0, burst), burst);
    assert!(
        frames >= 4 && frames <= 30,
        "expected smooth multi-frame glide, took {frames} frames"
    );
}

#[test]
fn handles_multibyte_utf8_and_long_unbroken_tokens_safely() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();
    let text = "🚀 https://example.com/very/long/unbroken/path/with/many/segments/日本語テスト/end";

    pacer.sync(id, 0, text, t0);
    let mut now = t0;
    for _ in 0..40 {
        let shown = pacer.shown(id, 0, text);
        assert!(text.starts_with(shown));
        if !pacer.is_pending() {
            break;
        }
        now += FRAME;
        pacer.sync(id, 0, text, now);
    }
    assert!(!pacer.is_pending());
    assert_eq!(pacer.shown(id, 0, text), text);
}

#[test]
fn stale_tab_gap_snaps_straight_to_caught_up() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();
    let burst = "A long paragraph that starts gliding and then the user switches away to another tab for a second.";

    assert!(pacer.sync(id, 0, burst, t0));
    assert!(pacer.is_pending());

    assert!(pacer.sync(id, 0, burst, t0 + SNAP_AFTER));
    assert!(!pacer.is_pending());
    assert_eq!(pacer.shown(id, 0, burst), burst);
}

#[test]
fn key_change_resets_cleanly_for_post_tool_answer() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();
    let pre_tool =
        "Checking your tasks now and reading the workspace so I can summarize everything.";
    pacer.sync(id, 0, pre_tool, t0);
    assert!(pacer.is_pending());

    let post_tool = "Done.";
    assert!(pacer.sync(id, 80, post_tool, t0 + FRAME));
    assert_eq!(pacer.shown(id, 80, post_tool), "Done.");
    assert!(!pacer.is_pending());
}

#[test]
fn chat_surface_paces_bursty_draft_across_maintain_frames() {
    let mut surface = crate::ChatSurface::new();
    surface.pending_user = Some("Explain streaming".into());
    let reply = MessageId::new();
    surface.pending_assistant_message_id = Some(reply);
    let burst = "Streaming responses arrive in irregular network bursts, so frame-paced reveal glides text smoothly onto screen instead of popping entire sentences at once.";
    surface.draft = burst.into();

    let t0 = Instant::now();
    assert!(surface.maintain(t0));
    assert!(surface.animating());
    assert!(surface.maintenance_deadline().is_some());

    let width = surface.conversation_rect().w;
    surface.rebuild_messages(width);
    let first_display = surface
        .message_layouts
        .iter()
        .find(|m| m.id == Some(reply))
        .expect("live reply layout")
        .display
        .clone();
    assert!(first_display.len() >= IMMEDIATE_CHARS);
    assert!(first_display.len() < burst.len());

    let mut now = t0;
    let mut steps = 0usize;
    let mut last_len = first_display.len();
    while surface.animating() && steps < 60 {
        now += FRAME;
        steps += 1;
        if surface.maintain(now) {
            surface.rebuild_messages(width);
            let shown = &surface
                .message_layouts
                .iter()
                .find(|m| m.id == Some(reply))
                .expect("live reply layout")
                .display;
            assert!(shown.len() >= last_len);
            last_len = shown.len();
        }
    }
    assert!(!surface.animating());
    let final_layout = surface
        .message_layouts
        .iter()
        .find(|m| m.id == Some(reply))
        .expect("live reply layout");
    assert_eq!(final_layout.display, burst);
    assert_eq!(final_layout.markdown, burst);
    assert!(
        steps >= 4 && steps <= 30,
        "expected smooth glide, took {steps} frames"
    );
}
