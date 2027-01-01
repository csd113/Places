use super::{CampaignProgress, CampaignSession, Published};

#[test]
fn late_receipts_preserve_completions_and_reset_only_after_success() -> Result<(), String> {
    let mut owner = CampaignSession::default();
    let progress = owner.progress.clone();
    let current = || {
        progress
            .lock()
            .map_err(|_poison| "campaign unavailable".to_string())
    };
    current()?.complete("first")?;
    let snapshot = current()?.clone();
    current()?.complete("second")?;
    assert!(
        owner
            .acknowledge((0, 1), false, Ok(Published::Saved(snapshot)))
            .is_none()
    );
    assert_eq!(current()?.favor_status("first"), Some("saved"));
    assert_eq!(current()?.favor_status("second"), Some("pending"));
    current()?.request_reset();
    assert!(
        owner
            .acknowledge((0, 2), true, Err("no space".into()))
            .is_some()
    );
    assert!(current()?.completed("first"));
    assert!(current()?.completed("second"));
    current()?.request_reset();
    current()?.complete("second")?;
    current()?.complete("third")?;
    let reset = CampaignProgress::empty_at(7);
    assert!(
        owner
            .acknowledge((0, 2), true, Ok(Published::Saved(reset)))
            .is_none()
    );
    let live = current()?;
    assert_eq!(live.generation(), 7);
    assert!(!live.completed("first"));
    assert_eq!(live.favor_status("second"), Some("pending"));
    assert_eq!(live.favor_status("third"), Some("pending"));
    assert!(owner.pending_updates(&live));
    Ok(())
}
