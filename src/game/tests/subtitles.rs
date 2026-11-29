//! Essential regression: consecutive speech was dropped by the modal panel.
//! Tiny strings and queue state verify order, retained long text, timed pages,
//! repeat suppression and reset. Zero-delta pause, cinematic-only forward controls and the
//! minimum reading time protect cinematic interruption without a real clock;
//! no assets, renderer, sleeps or map bake.
use super::*;

#[test]
fn conversation_holds_only_the_current_page_and_never_queues_another() {
    let mut speech = Subtitles::default();
    let family = [
        EntityHandle::from_parts(1, 0),
        EntityHandle::from_parts(2, 0),
    ];
    let other = [
        EntityHandle::from_parts(3, 0),
        EntityHandle::from_parts(4, 0),
    ];
    speech.begin_conversation("Shopper".into(), "Early shopping today.".into(), family);
    speech.begin_conversation("Other".into(), "No suspended backlog.".into(), other);
    assert_eq!(speech.queue.len(), 1);
    assert_eq!(
        speech.queue.front().and_then(|line| line.actors),
        Some(family)
    );
    speech.push("Sign".into(), &["Normal notice.".into()]);
    assert!(speech.navigate(sdl3::keyboard::Keycode::Backspace, false));
    assert_eq!(speech.queue.front().and_then(|line| line.actors), None);
    speech.clear();
    speech.begin_conversation("Shopper".into(), "Early shopping today.".into(), family);
    for _ in 0_u8..40 {
        speech.tick(0.1);
    }
    assert!(
        !speech.active(),
        "expiry releases the same participants as skip"
    );
}

#[test]
fn speech_retains_pages_and_consecutive_messages_without_blocking_gameplay() -> Result<(), String> {
    let mut speech = Subtitles::default();
    let lines = vec!["word ".repeat(60), "é".repeat(120)];
    speech.push("First".into(), &lines);
    speech.push("First".into(), &lines);
    speech.push("Second".into(), &["Still here.".into()]);
    assert_eq!(speech.queue.len(), 2);
    let first = speech.queue.front().ok_or("missing first speech")?;
    assert!(first.rows.iter().all(|s| s.chars().count() <= 54));
    assert_eq!(
        first
            .rows
            .concat()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>(),
        lines
            .concat()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
    );
    let pages = first.rows.len().div_ceil(2);
    speech.tick(0.1);
    let paused = speech.snapshot();
    for _ in 0_u8..10 {
        speech.tick(0.0);
    }
    assert_eq!(
        speech.snapshot(),
        paused,
        "pause preserves the reading clock"
    );
    assert!(
        !speech.navigate(sdl3::keyboard::Keycode::Escape, false),
        "ordinary Esc must remain available to pause or leave Test"
    );
    assert!(speech.navigate(sdl3::keyboard::Keycode::Return, true));
    speech.tick(0.1);
    let cinematic_page = speech.snapshot();
    for key in [
        sdl3::keyboard::Keycode::PageUp,
        sdl3::keyboard::Keycode::Backspace,
        sdl3::keyboard::Keycode::Escape,
    ] {
        assert!(!speech.navigate(key, true));
    }
    assert_eq!(
        speech.snapshot(),
        cinematic_page,
        "only forward changes cinematic dialogue"
    );
    assert!(speech.navigate(sdl3::keyboard::Keycode::PageUp, false));
    let reread = speech.queue.front().ok_or("missing reread speech")?;
    assert_eq!(reread.page, 0, "previous returns to the retained page");
    assert!(
        reread.elapsed.abs() < f32::EPSILON,
        "rereading gets fresh time"
    );
    for _ in 0..pages {
        speech.advance();
    }
    assert_eq!(
        speech.queue.front().map(|s| s.speaker.as_str()),
        Some("Second")
    );
    for _ in 0_u8..34 {
        speech.tick(0.1);
    }
    assert!(speech.active(), "short speech gets at least 3.5 seconds");
    for _ in 0_u8..2 {
        speech.tick(0.1);
    }
    assert!(!speech.active());
    speech.push("Again".into(), &["Repeated visit.".into()]);
    speech.clear();
    assert!(!speech.active());
    Ok(())
}
