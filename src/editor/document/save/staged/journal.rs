//! Publication intent is durable before the first project pathname changes.
//! A project supplied by someone else cannot authorize its own recovery. The
//! editor also holds a receipt for this exact marker in existing local state.
use super::{FileId, Receipt, Staged, Temp, read_bounded_file, sha256_hex};
use crate::engine::project::{MANIFEST_NAME, PENDING_EDITOR_SAVE, ProjectPath};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const VERSION: u8 = 1;
const MAX_JOURNAL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Intent {
    version: u8,
    pub manifest: Receipt,
    pub files: Vec<Record>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub target: ProjectPath,
    pub next: Temporary,
    pub prior: Option<Original>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Original {
    pub observed: Receipt,
    pub backup: Temporary,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Temporary {
    pub name: String,
    pub receipt: Receipt,
}

impl Temporary {
    fn from_temp(temp: &Temp) -> Result<Self, String> {
        let name = temp
            .path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or("Invalid staged filename")?;
        Ok(Self {
            name: name.to_owned(),
            receipt: temp.receipt.clone(),
        })
    }
}

impl Record {
    fn capture(root: &Path, file: &Staged) -> Result<Self, String> {
        let relative = file
            .path
            .strip_prefix(root)
            .map_err(|error| error.to_string())?;
        let components = relative
            .iter()
            .map(std::ffi::OsStr::to_str)
            .collect::<Option<Vec<_>>>()
            .ok_or("Invalid project filename")?;
        let prior = if let Some(previous) = &file.previous {
            Some(Original {
                observed: previous.observed.clone(),
                backup: Temporary::from_temp(&previous.backup)?,
            })
        } else {
            None
        };
        Ok(Self {
            target: ProjectPath::new(components.join("/"))?,
            next: Temporary::from_temp(&file.next)?,
            prior,
        })
    }
}

struct Evidence {
    path: PathBuf,
    receipt: Receipt,
}

impl Evidence {
    fn verify(&self) -> Result<(), String> {
        self.receipt.verify(&self.path)
    }

    fn remove(&self) -> Result<(), String> {
        self.verify()?;
        fs::remove_file(&self.path).map_err(|error| format!("{}: {error}", self.path.display()))
    }
}

pub(super) struct Pending {
    marker: Evidence,
    local: Evidence,
    folders: BTreeSet<PathBuf>,
}

// Include the canonical location and actual on-disk file identity. A copy of
// a pending marker, even byte-for-byte, does not authorize another restore.
fn local_proof(root: &Path, marker: &Receipt) -> Result<(PathBuf, Vec<u8>), String> {
    let state = fs::canonicalize(&crate::engine::paths::user()?.data)
        .map_err(|error| format!("Could not locate the editor's save receipts: {error}"))?;
    if state.starts_with(root) {
        return Err("Editor state must be outside the project for recoverable saves".into());
    }
    let location = sha256_hex(root.as_os_str().as_encoded_bytes());
    let bytes = serde_json::to_vec(&(location, marker)).map_err(|error| error.to_string())?;
    let name = format!("editor-save-{}.receipt", sha256_hex(&bytes));
    Ok((state.join(name), bytes))
}

fn sync_folder(path: &Path) -> Result<(), String> {
    // File contents have already been flushed on every platform. Unix
    // additionally supports ordering the directory entries around commit.
    if cfg!(unix) {
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| format!("Could not sync {}: {error}", path.display()))?;
    }
    Ok(())
}

fn folders(root: &Path, intent: &Intent) -> BTreeSet<PathBuf> {
    let mut folders = BTreeSet::new();
    let _inserted = folders.insert(root.to_owned());
    for record in &intent.files {
        let mut path = root.join(record.target.as_str());
        if path.pop() {
            let _added = folders.insert(path);
        }
    }
    folders
}

impl Pending {
    pub(super) fn begin(root: &Path, original: &[u8], writes: &[Staged]) -> Result<Self, String> {
        let manifest = root.join(MANIFEST_NAME);
        let intent = Intent {
            version: VERSION,
            manifest: Receipt::new(FileId::named(&manifest)?, original),
            files: writes
                .iter()
                .map(|item| Record::capture(root, item))
                .collect::<Result<_, _>>()?,
        };
        super::recovery::validate(root, &intent)?;
        let contents = serde_json::to_vec(&intent).map_err(|error| error.to_string())?;
        if u64::try_from(contents.len()).unwrap_or(u64::MAX) > MAX_JOURNAL_BYTES {
            return Err("The project save exceeds the recovery record size limit".into());
        }
        let mut staged_marker = Temp::stage(root, &contents, None)?;
        let (local_path, expected) = local_proof(root, &staged_marker.receipt)?;
        let state = local_path.parent().ok_or("Missing editor state folder")?;
        let mut staged_proof = Temp::stage(state, &expected, None)?;
        let pending = Self {
            marker: Evidence {
                path: root.join(PENDING_EDITOR_SAVE),
                receipt: staged_marker.receipt.clone(),
            },
            local: Evidence {
                path: local_path.clone(),
                receipt: staged_proof.receipt.clone(),
            },
            folders: folders(root, &intent),
        };
        staged_proof.publish(&local_path, None)?;
        if let Err(error) =
            sync_folder(state).and_then(|()| staged_marker.publish(&pending.marker.path, None))
        {
            pending.clear_proof();
            return Err(error);
        }
        Ok(pending)
    }

    pub(super) fn load(root: &Path) -> Result<(Self, Intent), String> {
        let path = root.join(PENDING_EDITOR_SAVE);
        let id = FileId::named(&path)?;
        let bytes = read_bounded_file(&path, MAX_JOURNAL_BYTES)?;
        let marker = Evidence {
            path,
            receipt: Receipt::new(id, &bytes),
        };
        let (proof, expected) = local_proof(root, &marker.receipt)?;
        let local = Evidence {
            receipt: Receipt::new(FileId::named(&proof).map_err(|error| {
                format!("Reopen on the original computer with the same editor state. Missing local receipt: {error}")
            })?, &expected),
            path: proof,
        };
        local.verify()?;
        marker.verify()?;
        let intent: Intent = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
        if intent.version != VERSION || intent.files.len() < 2 {
            return Err("Unsupported or incomplete save recovery record".into());
        }
        Ok((
            Self {
                marker,
                local,
                folders: folders(root, &intent),
            },
            intent,
        ))
    }

    pub(super) fn sync(&self) -> Result<(), String> {
        self.folders
            .iter()
            .try_for_each(|folder| sync_folder(folder))?;
        self.local.verify()?;
        self.marker.verify()
    }

    pub(super) fn finish(&self) -> Result<(), String> {
        self.sync()?;
        // Removing the intent commits the verified state. Cleanup problems
        // after this point must never trigger a second replacement.
        self.marker.remove()?;
        if let Some(root) = self.marker.path.parent()
            && let Err(error) = sync_folder(root)
        {
            crate::engine::logging::warn(error);
        }
        self.clear_proof();
        Ok(())
    }

    fn clear_proof(&self) {
        if let Err(error) = self.local.remove() {
            crate::engine::logging::warn(format!("Could not retire save receipt: {error}"));
        }
    }
}
