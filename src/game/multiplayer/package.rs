//! Exact package matching, consented transfer and no-replace installation.

use super::protocol::map_display_name;
use super::transport::{CHUNK_BYTES, Connection, Control, PackageOffer};
use crate::engine::loader::{LevelEntry, LevelSourceType};
use crate::engine::package::{archive, hash, is_package_path, world};
use crate::engine::resources;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(600);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(in crate::game) enum DownloadRetention {
    Keep,
    Session,
}

impl DownloadRetention {
    pub(in crate::game) const fn from_preference(keep: bool) -> Self {
        if keep { Self::Keep } else { Self::Session }
    }
}

#[derive(Clone)]
pub(in crate::game) struct SourceMap {
    pub(in crate::game) entry: LevelEntry,
    pub(in crate::game) revision: world::PackageRevision,
}

pub(in crate::game) struct ReadyPackage {
    pub(in crate::game) source: SourceMap,
    // Keep the verified file available to the game's loader through commit.
    pub(in crate::game) guard: File,
    pub(in crate::game) temporary: Option<Arc<archive::SessionArchive>>,
}

pub(super) struct LocalPackageLookup {
    pub(super) ready: Option<ReadyPackage>,
    pub(super) retained_error: Option<String>,
}

pub(super) fn host_offer(map: &SourceMap) -> Result<(PackageOffer, File), String> {
    let mut file = map.revision.hold(&map.entry.path, &map.entry.id)?;
    let bytes = file.metadata().map_err(|error| error.to_string())?.len();
    if bytes == 0 || bytes > archive::MAX_PROJECT_TRANSPORT_BYTES {
        return Err("The current package is outside the local multiplayer size limit".into());
    }
    let digest = digest_file(&mut file, bytes)?;
    map.revision.check_named_file(&map.entry.path)?;
    rewind(&mut file)?;
    let mut offer = PackageOffer {
        title: map_display_name(&map.entry.name),
        member: map.entry.id.clone(),
        bytes,
        digest,
    };
    offer.validate()?;
    Ok((offer, file))
}

pub(super) fn find_local(
    offer: &PackageOffer,
    levels: &archive::InstallRoot,
) -> Result<LocalPackageLookup, String> {
    let cached = levels
        .find(archive::RETAINED_DOWNLOADS, &file_name(offer))
        .and_then(|found| {
            let Some(path) = found else { return Ok(None) };
            open_matching(&path, offer, LevelSourceType::Installed)?
                .map(Some)
                .ok_or_else(|| "The saved multiplayer package disagrees with its file name".into())
        });
    let cache_error = match cached {
        Ok(Some(package)) => {
            return Ok(LocalPackageLookup {
                ready: Some(package),
                retained_error: None,
            });
        }
        Ok(None) => None,
        Err(error) => Some(error),
    };
    let assets = crate::engine::paths::assets()?.join("levels");
    let started = Instant::now();
    for (path, kind) in [
        (levels.path(), LevelSourceType::Installed),
        (assets.as_path(), LevelSourceType::Bundled),
    ] {
        if let Some(package) = find_in_directory(path, offer, kind, started)? {
            levels.verify()?;
            return Ok(LocalPackageLookup {
                ready: Some(package),
                retained_error: None,
            });
        }
    }
    Ok(LocalPackageLookup {
        ready: None,
        retained_error: cache_error,
    })
}

fn find_in_directory(
    directory: &Path,
    offer: &PackageOffer,
    kind: LevelSourceType,
    started: Instant,
) -> Result<Option<ReadyPackage>, String> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    for item in entries {
        resources::checkpoint()?;
        if started.elapsed() >= LOOKUP_TIMEOUT {
            return Err("Checking local packages took too long".into());
        }
        let candidate = item.map_err(|error| error.to_string())?.path();
        if is_package_path(&candidate)
            && let Ok(Some(package)) = open_matching(&candidate, offer, kind)
        {
            return Ok(Some(package));
        }
    }
    Ok(None)
}

fn open_matching(
    path: &Path,
    offer: &PackageOffer,
    source_type: LevelSourceType,
) -> Result<Option<ReadyPackage>, String> {
    let mut timing = crate::engine::perf::loading::StageTimer::new("shared-match");
    let canonical = fs::canonicalize(path).map_err(|error| error.to_string())?;
    let meta = fs::metadata(&canonical).map_err(|error| error.to_string())?;
    if !meta.is_file() || meta.len() != offer.bytes {
        return Ok(None);
    }
    let Some((revision, opened, guard)) =
        world::PackageRevision::open_matching(&canonical, &offer.member, |file| {
            digest_file(file, offer.bytes).map(|digest| digest == offer.digest)
        })?
    else {
        return Ok(None);
    };
    timing.step("named-file-and-member");
    Ok(Some(ReadyPackage {
        source: SourceMap {
            entry: make_entry(canonical, opened, source_type),
            revision,
        },
        guard,
        temporary: None,
    }))
}

fn make_entry(
    path: PathBuf,
    opened: world::OpenedPackage,
    source_type: LevelSourceType,
) -> LevelEntry {
    LevelEntry {
        id: opened.level.id,
        name: opened.project_map_name.unwrap_or(opened.level.name),
        retained_file: None,
        author: opened.level.author,
        path,
        source_type,
    }
}

pub(super) fn send_package(
    connection: &mut Connection<'_>,
    file: &mut File,
    bytes: u64,
) -> Result<(), String> {
    let started = Instant::now();
    let cap = transfer_end(started)?;
    let mut sent = 0_u64;
    let mut frame = Vec::new();
    copy_file(file, bytes, |portion| {
        connection.send_data(portion, &mut frame, cap)?;
        sent = sent.saturating_add(u64::try_from(portion.len()).map_err(|e| e.to_string())?);
        Ok(())
    })
    .and_then(|()| connection.send_until(&Control::DownloadFinished, cap))
    .map_err(|error| transfer_error("send", started, sent, bytes, &error))?;
    crate::engine::logging::info(format!(
        "[multiplayer] role=Host phase=transfer sent={sent} elapsed_ms={}",
        started.elapsed().as_millis()
    ));
    Ok(())
}

fn transfer_end(started: Instant) -> Result<Instant, String> {
    started
        .checked_add(TRANSFER_TIMEOUT)
        .ok_or_else(|| "Map transfer deadline overflowed".into())
}

fn transfer_error(
    operation: &str,
    started: Instant,
    completed: u64,
    bytes: u64,
    error: &str,
) -> String {
    format!(
        "Map {operation} failed after {completed}/{bytes} bytes in {} ms. {error}",
        started.elapsed().as_millis()
    )
}

pub(super) fn receive_package(
    connection: &mut Connection<'_>,
    offer: &PackageOffer,
    levels: &archive::InstallRoot,
    progress: &AtomicU64,
    retention: DownloadRetention,
    verifying: impl FnOnce() -> Result<(), String>,
) -> Result<ReadyPackage, String> {
    resources::checkpoint()?;
    let mut timing = crate::engine::perf::loading::StageTimer::new("shared-receive");
    let nonce = getrandom::u64().map_err(|error| error.to_string())?;
    let name = file_name(offer);
    let token = format!("{nonce:016x}");
    let mut temporary = match retention {
        DownloadRetention::Keep => levels.stage(archive::RETAINED_DOWNLOADS, &name, &token)?,
        DownloadRetention::Session => levels.stage_session(&name, &token)?,
    };
    let output = temporary.file();
    let started = Instant::now();
    let cap = transfer_end(started)?;
    let mut buffer = vec![0; CHUNK_BYTES];
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    while total < offer.bytes {
        transfer_checkpoint(started)?;
        let portion = connection
            .receive_data(&mut buffer, offer.bytes.saturating_sub(total), cap)
            .map_err(|error| transfer_error("download", started, total, offer.bytes, &error))?;
        output
            .write_all(portion)
            .map_err(|error| format!("Could not save multiplayer map data: {error}"))?;
        hasher.update(portion);
        total =
            total.saturating_add(u64::try_from(portion.len()).map_err(|error| error.to_string())?);
        progress.store(total, Ordering::Release);
    }
    let remaining = cap.saturating_duration_since(Instant::now());
    if !matches!(
        connection
            .wait_control(Duration::from_secs(10).min(remaining))
            .map_err(|error| transfer_error("completion", started, total, offer.bytes, &error))?,
        Control::DownloadFinished
    ) {
        return Err("The host did not finish the agreed package transfer".into());
    }
    if <[u8; 32]>::from(hasher.finalize()) != offer.digest {
        return Err("Downloaded map failed its SHA-256 check".into());
    }
    crate::engine::logging::info(format!(
        "[multiplayer] role=Guest phase=transfer received={total} elapsed_ms={} sha256={}",
        started.elapsed().as_millis(),
        hash::digest_hex(&offer.digest)
    ));
    timing.step("stream");
    verifying()?;
    output
        .sync_all()
        .map_err(|error| format!("Could not save multiplayer package: {error}"))?;
    temporary.verify(|file| {
        if digest_file(file, offer.bytes)? != offer.digest {
            return Err("The staged multiplayer map changed during verification".into());
        }
        world::validate_import_file(file)?;
        drop(world::open_level_file(file, &offer.member)?);
        Ok(())
    })?;
    timing.step("stage-sync-and-validation");
    connection.check_waiting_peer()?;
    // Publication is the commit point. Once a validated package is saved,
    // cancelling the join preserves that complete file.
    let published = temporary.publish(resources::checkpoint)?;
    timing.step("publication");
    let mut package = open_matching(&published.path, offer, LevelSourceType::Installed)?
        .ok_or("The multiplayer package destination contains different data")?;
    package.temporary = published.temporary.map(Arc::new);
    Ok(package)
}

fn file_name(offer: &PackageOffer) -> String {
    format!("{}.placesmap", hash::digest_hex(&offer.digest))
}

fn rewind(file: &mut File) -> Result<(), String> {
    let _offset = file
        .seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn digest_file(file: &mut File, bytes: u64) -> Result<[u8; 32], String> {
    rewind(file)?;
    let mut hasher = Sha256::new();
    copy_file(file, bytes, |portion| {
        hasher.update(portion);
        Ok(())
    })?;
    if file.metadata().map_err(|error| error.to_string())?.len() != bytes {
        return Err("The map file size changed during reading".into());
    }
    Ok(hasher.finalize().into())
}

fn copy_file(
    file: &mut File,
    bytes: u64,
    mut consume: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut input = file.take(bytes);
    let mut buffer = vec![0; CHUNK_BYTES];
    let started = Instant::now();
    while input.limit() > 0 {
        transfer_checkpoint(started)?;
        let count = input.read(&mut buffer).map_err(|error| error.to_string())?;
        if count == 0 {
            return Err("The map file ended before its declared length".into());
        }
        consume(buffer.get(..count).ok_or("Map read exceeds the buffer")?)?;
    }
    Ok(())
}

fn transfer_checkpoint(started: Instant) -> Result<(), String> {
    resources::checkpoint()?;
    if started.elapsed() >= TRANSFER_TIMEOUT {
        return Err("The map transfer took too long".into());
    }
    Ok(())
}
