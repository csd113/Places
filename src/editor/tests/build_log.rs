use super::{Arc, DialogError, Log, Progress, progress_lines};
use crate::map_compiler::events::Work;
use std::fs;

#[test]
fn report_keeps_the_stage_cause_and_only_relevant_local_diagnostics() {
    let mut text = "Project  Example\nLighting selection  Full Metal GPU\n".to_owned();
    progress_lines(
        &mut text,
        &Progress {
            source: "Example / hall".into(),
            variant: "full".into(),
            stage: "Diffuse bounce 1/2".into(),
            elapsed_millis: 2300,
            work: Some(Work {
                completed: 80,
                total: 200,
                unit: "receivers".into(),
            }),
        },
    );
    let home = std::env::home_dir().unwrap_or_default();
    let log = Log::from_parts(
        text,
        &format!(
            "GPU failed\nCaused by: missing row 2\n{}/map.placesmap",
            home.display()
        ),
        "[bake-direct] coverage incomplete\n[compiler] AUTH_TOKEN=private\n[unrelated] hello\nwarning: slow\0 upload",
    );
    for field in [
        "Example / hall",
        "Full Metal GPU",
        "Diffuse bounce 1/2",
        "2300 ms",
        "80 of 200 receivers",
        "Caused by: missing row 2",
        "coverage incomplete",
        "slow upload",
    ] {
        assert!(log.text.contains(field), "{field}");
    }
    for private in ["private", "unrelated", "\0"] {
        assert!(!log.text.contains(private), "log contains {private}");
    }
    if let Some(path) = home.to_str().filter(|s| s.len() > 1) {
        assert!(!log.text.contains(path), "log exposes home folder");
    }
}

#[test]
fn save_is_bound_to_the_displayed_error_and_never_replaces_a_file() -> Result<(), String> {
    let dir = std::env::temp_dir().join(format!("places-error-log-{}", std::process::id()));
    fs::create_dir(&dir).map_err(|err| err.to_string())?;
    let path = dir.join("error");
    let target = path.with_extension("txt");
    let mut log = Log::from_parts(String::new(), "Current failure", "");
    let previous = Log::from_parts(String::new(), "Previous failure", "");
    let report = Arc::clone(&log.text);
    log.save(&previous.text, Ok(vec![path.clone()]));
    log.save(&report, Err(DialogError::Canceled));
    log.save(&report, Ok(Vec::new()));
    assert!(
        log.notice.is_none() && !target.exists(),
        "stale or cancelled save wrote a report"
    );
    log.save(&report, Ok(vec![path]));
    assert!(matches!(log.notice, Some(Ok(_))), "save failed");
    assert_eq!(
        fs::read_to_string(&target).map_err(|err| err.to_string())?,
        &*report
    );
    let mut later = Log::from_parts(String::new(), "Later failure", "");
    let next = Arc::clone(&later.text);
    later.save(&next, Ok(vec![target.clone()]));
    assert!(
        matches!(later.notice, Some(Err(_))),
        "replacement was allowed"
    );
    assert_eq!(
        fs::read_to_string(&target).map_err(|err| err.to_string())?,
        &*report
    );
    log.save(&report, Ok(vec![dir.join("missing/error.txt")]));
    assert!(
        matches!(log.notice, Some(Err(_))),
        "write failure was silent"
    );
    assert_eq!(log.text, report);
    fs::remove_file(target)
        .and_then(|()| fs::remove_dir(dir))
        .map_err(|err| err.to_string())
}
