use super::{Work, measure, stage_title};

#[test]
fn stage_names_preserve_the_current_compiler_operation() {
    assert_eq!(
        stage_title("encoding world records"),
        "Encoding world records"
    );
    assert_eq!(stage_title(""), "Waiting for compiler");
}

#[test]
fn stage_progress_reports_its_actual_unit_and_handles_ends_and_unknown_totals() -> Result<(), String>
{
    let mut work = Work {
        completed: 13_568,
        total: 271_876,
        unit: "records".into(),
    };
    let (_, label) = measure(&work).ok_or("missing count")?;
    assert_eq!(label, "Stage 4%   13,568 of 271,876 records");
    work.unit = "batches".into();
    work.completed = work.total;
    let (fill, done) = measure(&work).ok_or("completed count missing")?;
    assert!(
        fill >= 1.0 && done.starts_with("Stage 100%") && done.ends_with("batches"),
        "{done}"
    );
    work.total = 0;
    assert!(measure(&work).is_none(), "zero denominator");
    work.total = 1;
    assert!(measure(&work).is_none(), "inconsistent counters");
    work.total = usize::MAX;
    work.completed = usize::MAX;
    assert!(measure(&work).is_some(), "largest counters overflowed");
    Ok(())
}
