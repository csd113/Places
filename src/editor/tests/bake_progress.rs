use super::{Work, measure, stage_title};

#[test]
fn bounce_number_is_independent_of_work_and_tiles() {
    assert_eq!(
        stage_title("Diffuse bounce 1/2"),
        "Baking indirect light   Pass 1 of 2"
    );
    assert_eq!(
        stage_title("Diffuse bounce 2/2 / reading and checking lighting"),
        "Checking indirect light   Pass 2 of 2"
    );
    assert!(
        stage_title("shared bounce 1/3").ends_with("Pass 1 of 3"),
        "missing shared bounce number"
    );
    assert!(
        stage_title("RTX lightmap post tile 3/5").ends_with("Tile 3 of 5"),
        "post work counts tiles"
    );
    for stage in [
        "base direct visibility",
        "switched bounce 1",
        "Diffuse bounce 3/2",
        "shared bounce 0/0",
        "reusing verified geometry, lighting, probes and collision",
        "",
    ] {
        let title = stage_title(stage);
        assert!(
            !title.is_empty() && !title.contains("Pass"),
            "{stage} should have a name without a pass index"
        );
    }
}

#[test]
fn stage_progress_reports_its_actual_unit_and_handles_ends_and_unknown_totals() -> Result<(), String>
{
    let mut work = Work {
        completed: 13_568,
        total: 271_876,
        unit: "receivers".into(),
    };
    let (_, label) = measure(&work).ok_or("missing count")?;
    assert_eq!(label, "Stage 4%   13,568 of 271,876 surface points");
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
