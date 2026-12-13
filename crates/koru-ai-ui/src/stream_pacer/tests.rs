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
        steps >= 4 && steps <= 45,
        "expected smooth glide + leading-edge fade settle, took {steps} frames"
    );
}

#[test]
fn edge_fade_eases_from_tip_to_solid_and_clears_on_flush_or_snap() {
    let mut pacer = StreamPacer::default();
    let id = MessageId::new();
    let t0 = Instant::now();

    assert!(pacer.edge_fade(t0).is_none());
    assert!(pacer.sync(id, 0, "Hello world", t0));

    let (w0, a0) = pacer
        .edge_fade(t0)
        .expect("fade active immediately on reveal");
    assert!((w0 - FADE_MAX_WIDTH).abs() < 0.01);
    assert!((a0 - FADE_MIN_ALPHA).abs() < 0.01);

    let (w_mid, a_mid) = pacer
        .edge_fade(t0 + FADE_DURATION / 2)
        .expect("fade active mid-way");
    assert!(w_mid < w0 && w_mid > 0.0);
    assert!(a_mid > a0 && a_mid < 1.0);

    // Once FADE_DURATION elapses, fade settles and step_fade requests one final
    // paint before going completely idle.
    let done = t0 + FADE_DURATION;
    assert!(pacer.edge_fade(done).is_none());
    assert!(pacer.step_fade(done));
    assert!(!pacer.step_fade(done + FRAME));

    // Flushing clears fade immediately.
    assert!(pacer.sync(id, 0, "Hello world again", done + FRAME));
    assert!(pacer.is_fading(done + FRAME));
    pacer.flush(id, 0, "Hello world again");
    assert!(!pacer.is_fading(done + FRAME));
}

#[test]
fn fade_settle_repaints_without_reflow_and_respects_reduced_motion() {
    let mut surface = crate::ChatSurface::new();
    surface.pending_user = Some("Hi".into());
    let reply = MessageId::new();
    surface.pending_assistant_message_id = Some(reply);
    surface.draft = "Short reply.".into();

    let t0 = Instant::now();
    assert!(surface.maintain(t0));
    let width = surface.conversation_rect().w;
    surface.rebuild_messages(width);
    surface.messages_dirty = false;

    // Text is already fully revealed, but the leading-edge fade still animates
    // via paint-only frames without marking messages_dirty (zero reflow).
    assert!(surface.animating());
    let t1 = t0 + FRAME;
    assert!(surface.maintain(t1));
    assert!(
        !surface.messages_dirty,
        "leading-edge fade settle must never trigger text reflow"
    );

    // After FADE_DURATION, the final settle frame fires once and stops.
    let t_done = t0 + FADE_DURATION;
    assert!(surface.maintain(t_done));
    assert!(!surface.messages_dirty);
    assert!(!surface.animating());

    // Under reduced motion, no fade frames are requested once text is caught up.
    let mut reduced = crate::ChatSurface::new();
    reduced.set_reduced_motion(true);
    reduced.pending_user = Some("Hi".into());
    let reply2 = MessageId::new();
    reduced.pending_assistant_message_id = Some(reply2);
    reduced.draft = "Short reply.".into();
    assert!(reduced.maintain(t0));
    assert!(!reduced.animating());
}
