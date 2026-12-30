//! Restore a complete savepoint before parsing any potentially mixed member.
//! All paths and both sides of every rename are checked before the first
//! change, then rechecked at each step. Reapplying a rollback is harmless.
use super::journal::{Intent, Pending, Record, Temporary};
use super::{FileId, Receipt, Temp};
use crate::editor::document::{Document, member_publication, project};
use crate::engine::project::{MANIFEST_NAME, MAX_MANIFEST_BYTES, ProjectManifest};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Staged,
    Published,
    Restored,
}

fn exists(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn absent(path: &Path) -> Result<(), String> {
    if exists(path)? {
        return Err(format!("Unexpected file at {}", path.display()));
    }
    Ok(())
}

fn temporary(target: &Path, item: &Temporary) -> Result<PathBuf, String> {
    let name = item.name.as_str();
    let valid = name
        .strip_prefix(".places-editor-")
        .and_then(|suffix| suffix.strip_suffix(".tmp"))
        .and_then(|suffix| suffix.split_once('-'))
        .is_some_and(|(pid, sequence)| {
            pid.parse::<u32>().is_ok() && sequence.parse::<u64>().is_ok()
        });
    if !valid {
        return Err("Invalid editor save staging name".into());
    }
    Ok(target.with_file_name(name))
}

fn limit(record: &Record) -> Result<u64, String> {
    let path = &record.target;
    if path.as_str() == MANIFEST_NAME && record.prior.is_some() {
        Ok(MAX_MANIFEST_BYTES)
    } else if path.require_role("levels", "json").is_ok() {
        // check_manifest also verifies a new source against the exact
        // one-member append and the staged manifest receipt.
        Ok(crate::engine::level::MAX_LEVEL_JSON_BYTES)
    } else if path.require_role("scripts", "luau").is_ok() {
        Ok(crate::engine::scripting::MAX_SOURCE_BYTES)
    } else if record.prior.is_none()
        && path.as_str() == format!("thumbnails/{}.png", record.next.receipt.digest)
    {
        Ok(crate::engine::package::project::MAX_THUMBNAIL_BYTES)
    } else if record.prior.is_none()
        && path.as_str() == format!("game_modes/{}.json", record.next.receipt.digest)
    {
        Ok(crate::engine::game_mode::MAX_MODE_BYTES)
    } else {
        Err(format!("Unexpected recovery path {}", path.as_str()))
    }
}

struct File<'a> {
    record: &'a Record,
    target: PathBuf,
    next: PathBuf,
    backup: Option<PathBuf>,
}

impl<'a> File<'a> {
    fn prepare(
        root: &Path,
        record: &'a Record,
        names: &mut BTreeSet<String>,
    ) -> Result<Self, String> {
        let max = limit(record)?;
        let target = root.join(record.target.as_str());
        let parent = target.parent().ok_or("Missing save folder")?;
        if fs::canonicalize(parent).map_err(|error| error.to_string())? != parent
            || record.next.receipt.size > max
        {
            return Err(format!("Unsafe recovery target {}", target.display()));
        }
        let next = temporary(&target, &record.next)?;
        let backup = if let Some(prior) = &record.prior {
            if prior.observed.size > max
                || prior.observed.size != prior.backup.receipt.size
                || prior.observed.digest != prior.backup.receipt.digest
                || prior.observed.id == prior.backup.receipt.id
                || prior.observed.id == record.next.receipt.id
                || prior.backup.receipt.id == record.next.receipt.id
            {
                return Err(format!("Invalid save backup for {}", target.display()));
            }
            Some(temporary(&target, &prior.backup)?)
        } else {
            None
        };
        for path in [&target, &next].into_iter().chain(backup.iter()) {
            let name = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_str()
                .ok_or("Invalid staged project path")?
                .to_lowercase();
            if !names.insert(name) {
                return Err(format!("Repeated recovery path {}", path.display()));
            }
        }
        Ok(Self {
            record,
            target,
            next,
            backup,
        })
    }

    fn phase(&self) -> Result<Phase, String> {
        let current = exists(&self.target)?
            .then(|| FileId::named(&self.target))
            .transpose()?;
        let next = &self.record.next.receipt;
        if let Some(prior) = &self.record.prior {
            let backup = self.backup.as_deref().ok_or("Missing save backup")?;
            if current.as_ref() == Some(&prior.backup.receipt.id) {
                absent(backup)?;
                absent(&self.next)?;
                prior.backup.receipt.verify(&self.target)?;
                return Ok(Phase::Restored);
            }
            prior.backup.receipt.verify(backup)?;
            if current.as_ref() == Some(&prior.observed.id) {
                next.verify(&self.next)?;
                prior.observed.verify(&self.target)?;
                return Ok(Phase::Staged);
            }
        } else if current.is_none() {
            next.verify(&self.next)?;
            return Ok(Phase::Staged);
        }
        absent(&self.next)?;
        next.verify(&self.target)?;
        Ok(Phase::Published)
    }

    fn manifest(&self, original: &Receipt) -> Result<Vec<u8>, String> {
        let prior = self
            .record
            .prior
            .as_ref()
            .ok_or("Missing original manifest")?;
        if &prior.observed != original {
            return Err("Conflicting original manifest identities".into());
        }
        match self.phase()? {
            Phase::Staged => original.read(&self.target),
            Phase::Published => prior
                .backup
                .receipt
                .read(self.backup.as_deref().ok_or("Missing staged manifest")?),
            Phase::Restored => prior.backup.receipt.read(&self.target),
        }
    }

    fn undo(&self) -> Result<(), String> {
        if self.phase()? == Phase::Published {
            if let (Some(prior), Some(backup)) = (&self.record.prior, &self.backup) {
                prior.backup.receipt.id.check(backup)?;
                self.record.next.receipt.id.check(&self.target)?;
            }
            self.backup
                .as_ref()
                .map_or_else(
                    // A creation moves back to its unique staging name so
                    // recovery can restart without replacing another file.
                    || crate::engine::package::archive::rename_noreplace(&self.target, &self.next),
                    |backup| fs::rename(backup, &self.target),
                )
                .map_err(|error| format!("Could not restore {}: {error}", self.target.display()))?;
        }
        Ok(())
    }

    fn cleanup(&self) {
        // Temp's checked cleanup refuses a different file at a reused name.
        let retire = |path: &Path, receipt: &Receipt| {
            drop(Temp {
                path: path.to_owned(),
                receipt: receipt.clone(),
                owned: true,
            });
        };
        retire(&self.next, &self.record.next.receipt);
        if let (Some(prior), Some(backup)) = (&self.record.prior, &self.backup) {
            retire(backup, &prior.backup.receipt);
        }
    }
}

/// A creation is allowed only as the single exact member appended by Add or
/// Import. Rebuild that append even after a partial rollback has restored the
/// manifest and removed its newly published bytes.
fn check_addition(
    old: &[u8],
    manifest: &ProjectManifest,
    change: &File<'_>,
    source: &File<'_>,
) -> Result<(), String> {
    let path = match source.phase()? {
        Phase::Staged => &source.next,
        Phase::Published => &source.target,
        Phase::Restored => return Err("A new member cannot have a previous file.".into()),
    };
    let bytes = source.record.next.receipt.read(path)?;
    let level = member_publication::standalone_level(&bytes)?;
    let member = project::new_member(&level)?;
    if member.source != source.record.target {
        return Err("The new level ID and save destination disagree.".into());
    }
    let mut proposed = manifest.clone();
    proposed.levels.push(member);
    let encoded = Document::manifest_delta(old, manifest, &proposed)?;
    let receipt = &change.record.next.receipt;
    if receipt.size != u64::try_from(encoded.len()).unwrap_or(u64::MAX)
        || receipt.digest != super::sha256_hex(&encoded)
    {
        return Err("New level does not match the staged project manifest.".into());
    }
    Ok(())
}

fn check_manifest(root: &Path, intent: &Intent, files: &[File<'_>]) -> Result<(), String> {
    if intent.manifest.size > MAX_MANIFEST_BYTES {
        return Err("Oversized recovery manifest".into());
    }
    let change = files
        .iter()
        .find(|file| file.record.target.as_str() == MANIFEST_NAME);
    let bytes = if let Some(file) = change {
        file.manifest(&intent.manifest)?
    } else {
        intent.manifest.read(&root.join(MANIFEST_NAME))?
    };
    let manifest = ProjectManifest::from_json(&bytes)?;
    let mut appended = false;
    for file in files {
        let target = &file.record.target;
        if target.require_role("levels", "json").is_err() {
            continue;
        }
        if file.record.prior.is_none() {
            if appended {
                return Err("A save can add only one new member.".into());
            }
            let entry = change.ok_or("New level is missing its manifest change.")?;
            check_addition(&bytes, &manifest, entry, file)?;
            appended = true;
        } else if !manifest
            .levels
            .iter()
            .any(|member| member.source == *target)
        {
            return Err(format!(
                "Undeclared member in save recovery: {}",
                target.as_str()
            ));
        }
    }
    Ok(())
}

fn paths<'a>(root: &Path, intent: &'a Intent) -> Result<Vec<File<'a>>, String> {
    let mut names = BTreeSet::new();
    let files = intent
        .files
        .iter()
        .map(|record| File::prepare(root, record, &mut names))
        .collect::<Result<Vec<_>, _>>()?;
    check_manifest(root, intent, &files)?;
    Ok(files)
}

pub(super) fn validate(root: &Path, intent: &Intent) -> Result<(), String> {
    paths(root, intent).map(drop)
}

pub(super) fn restore(root: &Path) -> Result<(), String> {
    let (pending, intent) = Pending::load(root)?;
    let files = paths(root, &intent)?;
    for file in &files {
        let _verified = file.phase()?;
    }
    pending.sync()?;
    for file in files.iter().rev() {
        file.undo()?;
    }
    let mut staged = Vec::new();
    for file in &files {
        match file.phase()? {
            Phase::Staged => staged.push(file),
            Phase::Restored => {}
            Phase::Published => return Err(format!("Still published: {}", file.target.display())),
        }
    }
    check_manifest(root, &intent, &files)?;
    pending.finish()?;
    for file in staged {
        file.cleanup();
    }
    Ok(())
}
