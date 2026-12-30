//! Owned, content-addressed disk staging for a complete project export.
//! Only record identities/sizes stay resident between member preparations.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::engine::package::{MAX_ENTRIES, MAX_PROJECT_TOTAL_BYTES};
use crate::engine::package::{PackageReader, archive, hash};

pub(super) struct ProjectSpool {
    root: PathBuf,
    staging: Rc<archive::OwnedStaging>,
    records: BTreeMap<String, archive::SpoolEntry>,
    total: u64,
}

impl ProjectSpool {
    pub(super) fn new_owned(staging: Rc<archive::OwnedStaging>) -> Result<Self, String> {
        staging.create_directories(Path::new("records"))?;
        Ok(Self {
            root: staging.path()?.join("records"),
            staging,
            records: BTreeMap::new(),
            total: 0,
        })
    }

    pub(super) fn add_source(&mut self, bytes: &[u8]) -> Result<String, String> {
        self.add_bytes(
            bytes,
            archive::RecordKind::Binary,
            hash::sha256_checked(bytes)?,
        )
    }

    pub(super) fn add_prepared(&mut self, entry: &archive::PendingEntry) -> Result<String, String> {
        // Fresh binary records were hashed at insertion. Check again while
        // streaming the spool to the final ZIP and reading the written archive.
        let digest = match hash::sha256_from_blob_name(&entry.name) {
            Some(sha256) => sha256,
            None => hash::sha256_checked(&entry.bytes)?,
        };
        self.add_bytes(
            &entry.bytes,
            archive::RecordKind::for_name(&entry.name),
            digest,
        )
    }

    fn add_bytes(
        &mut self,
        bytes: &[u8],
        kind: archive::RecordKind,
        sha256: String,
    ) -> Result<String, String> {
        let name = format!("blobs/{sha256}.record");
        if let Some(previous) = self.records.get_mut(&name) {
            if previous.bytes != u64::try_from(bytes.len()).map_err(|error| error.to_string())? {
                return Err("Project record identity has conflicting lengths".into());
            }
            if kind == archive::RecordKind::Metadata {
                previous.kind = kind;
            }
            return Ok(name);
        }
        let mut file = self.incoming()?;
        for block in bytes.chunks(64 * 1024) {
            super::progress::check_cancelled()?;
            file.write_all(block).map_err(|error| error.to_string())?;
        }
        drop(file);
        self.finish(
            u64::try_from(bytes.len()).map_err(|error| error.to_string())?,
            sha256,
            kind,
            None,
        )
    }

    /// Keep a verified owned compressed snapshot instead of decoded disk bytes.
    pub(super) fn add_compressed_entry<R: Read + Seek>(
        &mut self,
        reader: &mut PackageReader<R>,
        name: &str,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<String, String> {
        check()?;
        if let Some(digest) = hash::sha256_from_blob_name(name) {
            let physical = format!("blobs/{digest}.record");
            if let Some(previous) = self.records.get(&physical) {
                // Reuse is reached only after full member verification. A
                // shared content-addressed record needs just one owned copy.
                if previous.bytes != reader.entry_size(name)? {
                    return Err("Shared project record length changed".into());
                }
                return Ok(physical);
            }
        }
        let file = self.incoming()?;
        let (bytes, sha256, compressed) = reader.snapshot_compressed_entry(name, file, check)?;
        self.finish(
            bytes,
            sha256,
            archive::RecordKind::for_name(name),
            Some(compressed),
        )
    }

    fn incoming(&self) -> Result<File, String> {
        self.staging.create_file(&self.root.join("incoming"))
    }

    fn finish(
        &mut self,
        bytes: u64,
        sha256: String,
        kind: archive::RecordKind,
        compressed: Option<archive::CompressedRecord>,
    ) -> Result<String, String> {
        let name = format!("blobs/{sha256}.record");
        let incoming = self.root.join("incoming");
        if let Some(previous) = self.records.get(&name) {
            if previous.bytes != bytes {
                return Err("Project record identity has conflicting lengths".into());
            }
            self.staging.remove_file(&incoming)?;
            return Ok(name);
        }
        let total = self
            .total
            .checked_add(bytes)
            .ok_or("Project byte total overflows")?;
        // Reserve one archive entry for the bounded project index. Its bytes
        // are included by the final project archive writer's aggregate check.
        if total > MAX_PROJECT_TOTAL_BYTES || self.records.len() >= MAX_ENTRIES.saturating_sub(1) {
            return Err("Project exceeds package size/record limits".into());
        }
        let path = self.root.join(format!("{sha256}.record"));
        self.staging.finish_record(&incoming, &path)?;
        let _old = self.records.insert(
            name.clone(),
            archive::SpoolEntry {
                compressed,
                kind,
                name: name.clone(),
                path,
                bytes,
                sha256,
            },
        );
        self.total = total;
        Ok(name)
    }

    pub(super) const fn total(&self) -> u64 {
        self.total
    }

    pub(super) const fn len(&self) -> usize {
        self.records.len()
    }

    pub(super) fn into_entries(self) -> Vec<archive::SpoolEntry> {
        self.records.into_values().collect()
    }
}
