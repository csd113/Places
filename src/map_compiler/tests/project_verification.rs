//! A single editor starter and an uncompressed 16x9 PNG exercise the CLI,
//! the actual Static export and record reuse without a lightmap solve or GPU.
use super::{BuildRequest, CliError, LightmapQuality, compiler, dispatch};
use crate::editor::document::Document;
use crate::engine::package::{MAX_BINARY_BYTES, archive, project};
use crate::engine::project::{MANIFEST_NAME, ProjectPath};
use compiler::tests::Fixture;
use std::fs;

const IMAGE: &str = "thumbnails/menu.png";
const PROJECT_IMAGE: &str = "thumbnails/project.png";

fn thumbnail(shade: u8) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 16, 9);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::NoCompression);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(&[shade; 16 * 9 * 3])
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(bytes)
}

fn verify_args(request: &BuildRequest) -> [String; 6] {
    [
        "verify-project".into(),
        request.source.display().to_string(),
        "--package".into(),
        request.out.display().to_string(),
        "--json".into(),
        "--require-current".into(),
    ]
}

fn export_starter(fixture: &Fixture, first: &[u8]) -> Result<BuildRequest, String> {
    let root = &fixture.0;
    let request = BuildRequest {
        source: root.join("project"),
        project_level: None,
        out: root.join("test.placesmap"),
        asset_root: crate::engine::paths::assets()?.into(),
        variants: vec![LightmapQuality::Off],
        workers: 1,
        force: false,
        compact: false,
        capture_probes: true,
    };
    let mut editor = Document::create(&request.source, "entry", "Menu test")?;
    fs::create_dir(request.source.join("thumbnails")).map_err(|error| error.to_string())?;
    // Two logical paths initially share the same physical record.
    for path in [IMAGE, PROJECT_IMAGE] {
        fs::write(request.source.join(path), first).map_err(|error| error.to_string())?;
    }
    editor.update_manifest("thumbnail", IMAGE)?;
    let mut manifest = editor.manifest().clone();
    manifest.thumbnail = Some(ProjectPath::new(PROJECT_IMAGE.into())?);
    fs::write(
        request.source.join(MANIFEST_NAME),
        serde_json::to_vec(&manifest).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    assert!(compiler::distribution::export(&request)?.rebuilt);
    Ok(request)
}

fn check_sources(request: &BuildRequest, expected: &[(&str, &str)]) -> Result<(), String> {
    let report = compiler::verify_project(&request.source, &request.out, &request.asset_root)?;
    assert!(!report.current);
    assert_eq!(
        report.integrity_valid,
        !expected.iter().any(|(kind, _)| *kind == "corrupt")
    );
    assert_eq!(report.members.len(), 1);
    assert!(
        report
            .members
            .iter()
            .all(|member| member.current && !member.bake_required),
        "source-only changes must leave compiled member decisions intact"
    );
    let json = serde_json::to_value(&report).map_err(|error| error.to_string())?;
    let differences = json
        .get("source_differences")
        .and_then(serde_json::Value::as_array)
        .ok_or("Missing JSON source diagnostics")?;
    assert_eq!(differences.len(), expected.len());
    for &(kind, path) in expected {
        assert!(
            differences
                .iter()
                .any(
                    |row| row.get("kind").and_then(serde_json::Value::as_str) == Some(kind)
                        && row.get("path").and_then(serde_json::Value::as_str) == Some(path)
                ),
            "{json}"
        );
        assert!(
            report
                .source_differences
                .iter()
                .any(|difference| difference.to_string().contains(path)),
            "missing {path} in human output"
        );
    }
    Ok(())
}

#[test]
fn project_verification_tracks_exact_editable_thumbnail_bytes() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let first = thumbnail(15)?;
    let next = thumbnail(80)?;
    assert_eq!(first.len(), next.len());
    let request = export_starter(&fixture, &first)?;
    let args = verify_args(&request);
    assert!(dispatch(&args).is_ok(), "unchanged project should verify");
    assert!(!compiler::distribution::export(&request)?.rebuilt);
    for image in [PROJECT_IMAGE, IMAGE] {
        let path = request.source.join(image);
        fs::write(&path, &next).map_err(|error| error.to_string())?;
        check_sources(&request, &[("stale", image)])?;
        assert!(dispatch(args.get(..4).ok_or("Missing ordinary arguments")?).is_ok());
        assert!(
            matches!(dispatch(&args), Err(CliError::Failure(message)) if message.contains(image)),
            "strict verification missed a same-length thumbnail replacement"
        );
        fs::write(&path, &first).map_err(|error| error.to_string())?;
        assert!(
            dispatch(&args).is_ok(),
            "restoring original bytes must pass"
        );
    }
    fs::write(request.source.join(IMAGE), next).map_err(|error| error.to_string())?;
    let previous = project::inspect(&request.out)?.ok_or("Missing project")?;
    let refreshed = compiler::distribution::export(&request)?;
    assert!(refreshed.rebuilt, "export should refresh editable bytes");
    assert!(
        refreshed
            .cache_decisions
            .iter()
            .any(|decision| decision.stage == "entry/package" && decision.status == "hit")
    );
    let current = project::inspect(&request.out)?.ok_or("Missing refreshed project")?;
    assert_eq!(
        previous.levels.first().map(|level| &level.records),
        current.levels.first().map(|level| &level.records),
        "all prepared records must be reused"
    );
    assert!(dispatch(&args).is_ok(), "refreshed project must verify");
    Ok(())
}

#[test]
fn project_verification_distinguishes_path_changes_from_damaged_records() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let request = export_starter(&fixture, &thumbnail(15)?)?;
    let mut editor = Document::open(&request.source)?;
    let renamed = "thumbnails/renamed.png";
    let _copied = fs::copy(request.source.join(IMAGE), request.source.join(renamed))
        .map_err(|error| error.to_string())?;
    editor.update_manifest("thumbnail", renamed)?;
    check_sources(
        &request,
        &[
            ("missing", renamed),
            ("extra", IMAGE),
            ("stale", MANIFEST_NAME),
        ],
    )?;
    assert!(matches!(
        dispatch(&verify_args(&request)),
        Err(CliError::Failure(_))
    ));
    assert!(compiler::distribution::export(&request)?.rebuilt);
    assert!(dispatch(&verify_args(&request)).is_ok());

    let index = project::inspect(&request.out)?.ok_or("Missing project")?;
    let damaged = index
        .sources
        .get(&ProjectPath::new(renamed.into())?)
        .ok_or("Missing image")?;
    let mut reader = compiler::open_package(&request.out)?;
    let mut entries = Vec::new();
    for name in reader.names().to_vec() {
        let mut bytes = reader.read_entry(&name, MAX_BINARY_BYTES)?;
        if &name == damaged {
            bytes.fill(0);
        }
        entries.push(archive::PendingEntry { name, bytes });
    }
    drop(reader);
    archive::write_archive(&request.out, entries)?;
    check_sources(
        &request,
        &[("corrupt", renamed), ("corrupt", PROJECT_IMAGE)],
    )?;
    assert!(
        matches!(dispatch(&verify_args(&request)), Err(CliError::Failure(message)) if message.contains("integrity"))
    );
    let error = compiler::distribution::export(&request)
        .err()
        .ok_or("replaced damaged archive")?;
    assert!(error.contains("integrity"), "{error}");
    Ok(())
}
