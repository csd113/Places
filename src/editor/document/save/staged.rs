//! A staged write owns only its temporary names. A rollback may touch the
//! destination only while both the file identity and committed bytes match.
mod journal;
mod recovery;

use super::{Output, Write, available};
use crate::editor::document::persistence;
use crate::engine::package::hash::sha256_hex;
use crate::engine::project::read_bounded_file;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct FileId {
    #[cfg(unix)]
    node: (u64, u64),
    #[cfg(windows)]
    node: crate::engine::package::world::windows_identity::FileId,
}

impl FileId {
    fn capture(file: &File) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        let info = file.metadata().map_err(|error| error.to_string())?;
        if !info.is_file() {
            return Err("Project output must be a regular file".into());
        }
        Ok(Self {
            #[cfg(unix)]
            node: (info.dev(), info.ino()),
            #[cfg(windows)]
            node: crate::engine::package::world::windows_identity::FileId::from_file(file)
                .map_err(|error| error.to_string())?,
        })
    }

    fn named(path: &Path) -> Result<Self, String> {
        if !path
            .symlink_metadata()
            .map_err(|error| error.to_string())?
            .is_file()
            || fs::canonicalize(path).map_err(|error| error.to_string())? != path
        {
            return Err(format!("Project output is redirected: {}", path.display()));
        }
        let file = crate::editor::document::member_publication::open_regular(path)?;
        Self::capture(&file)
    }

    fn check(&self, path: &Path) -> Result<(), String> {
        if Self::named(path)? != *self {
            return Err(format!(
                "Project file replaced during save: {}",
                path.display()
            ));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: FileId,
    size: u64,
    digest: String,
}

impl Receipt {
    fn new(id: FileId, bytes: &[u8]) -> Self {
        Self {
            id,
            size: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            digest: sha256_hex(bytes),
        }
    }

    fn verify(&self, path: &Path) -> Result<(), String> {
        self.read(path).map(drop)
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, String> {
        let id = FileId::named(path)?;
        if id != self.id {
            return Err(format!(
                "Project file replaced during save: {}",
                path.display()
            ));
        }
        let bytes = read_bounded_file(path, self.size)?;
        if Self::new(id, &bytes) != *self || FileId::named(path)? != self.id {
            return Err(format!(
                "Project file changed during save: {}",
                path.display()
            ));
        }
        Ok(bytes)
    }
}

struct Temp {
    path: PathBuf,
    receipt: Receipt,
    owned: bool,
}

impl Temp {
    fn stage(
        parent: &Path,
        bytes: &[u8],
        permissions: Option<fs::Permissions>,
    ) -> Result<Self, String> {
        let (path, mut file) = persistence::reserve_temporary(parent)?;
        let mut staged = Self {
            receipt: Receipt::new(FileId::capture(&file)?, bytes),
            path,
            owned: true,
        };
        if let Err(problem) = persistence::write_contents(&mut file, &staged.path, bytes) {
            // A short write still belongs to us if the file is exactly the
            // prefix we supplied. Preserve any externally replaced content.
            if let Some(prefix) = file
                .metadata()
                .ok()
                .and_then(|info| usize::try_from(info.len()).ok())
                .and_then(|size| bytes.get(..size))
            {
                staged.receipt.size = u64::try_from(prefix.len()).unwrap_or(u64::MAX);
                staged.receipt.digest = sha256_hex(prefix);
            }
            drop(file);
            return Err(problem);
        }
        if let Some(mode) = permissions {
            file.set_permissions(mode)
                .map_err(|error| error.to_string())?;
        }
        drop(file);
        staged.receipt.verify(&staged.path)?;
        Ok(staged)
    }

    fn publish(&mut self, destination: &Path, replace: Option<&Receipt>) -> Result<(), String> {
        self.receipt.verify(&self.path)?;
        let result = if let Some(current) = replace {
            current.verify(destination)?;
            self.receipt.id.check(&self.path)?;
            current.id.check(destination)?;
            fs::rename(&self.path, destination)
        } else {
            crate::engine::package::archive::rename_noreplace(&self.path, destination)
        };
        result.map_err(|error| format!("Could not publish {}: {error}", destination.display()))?;
        self.owned = false;
        Ok(())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        // An unwinding publisher may still have a live recovery record.
        if !self.owned || std::thread::panicking() {
            return;
        }
        let result = self
            .receipt
            .verify(&self.path)
            .and_then(|()| fs::remove_file(&self.path).map_err(|error| error.to_string()));
        if let Err(error) = result {
            crate::engine::logging::warn(format!(
                "Could not safely clean up save staging at {}: {error}",
                self.path.display()
            ));
        }
    }
}

struct Previous {
    observed: Receipt,
    backup: Temp,
}

pub(super) struct Staged {
    path: PathBuf,
    created_parent: bool,
    pub(super) output: Output,
    pub(super) bytes: Vec<u8>,
    next: Temp,
    previous: Option<Previous>,
    committed: bool,
}

impl Staged {
    pub(super) fn prepare(root: &Path, write: Write<'_>) -> Result<Self, String> {
        let Write {
            output,
            path,
            bytes,
            original,
        } = write;
        if !path.starts_with(root) {
            return Err(format!("Source outside the project: {}", path.display()));
        }
        let parent = path.parent().ok_or("Missing project output folder")?;
        let mut created_parent = false;
        if original.is_none() {
            if !available(root, &path)? {
                return Err(format!("Refusing to overwrite {}", path.display()));
            }
            if !parent.try_exists().map_err(|error| error.to_string())? {
                fs::create_dir(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
                created_parent = true;
            }
        }
        if fs::canonicalize(parent).map_err(|error| error.to_string())? != parent {
            return Err(format!("Output folder changed: {}", parent.display()));
        }
        let (previous, mode) = if let Some(prior) = original {
            let observed = Receipt::new(FileId::named(&path)?, prior);
            observed.verify(&path)?;
            let permissions = fs::metadata(&path)
                .map_err(|error| error.to_string())?
                .permissions();
            let backup = Temp::stage(parent, prior, Some(permissions.clone()))?;
            (Some(Previous { observed, backup }), Some(permissions))
        } else {
            (None, None)
        };
        let next = Temp::stage(parent, &bytes, mode)?;
        Ok(Self {
            path,
            created_parent,
            output,
            bytes,
            next,
            previous,
            committed: false,
        })
    }

    pub(super) fn notify(&self, observer: &dyn super::super::SavedOutput) {
        let receipt = &self.next.receipt;
        let identity =
            super::super::member_publication::open_regular(&self.path).and_then(|file| {
                if FileId::capture(&file)? != receipt.id {
                    return Err(format!(
                        "Saved output was replaced: {}",
                        self.path.display()
                    ));
                }
                crate::engine::package::world::PackageFileIdentity::from_file(&file)
            });
        observer.published(
            &self.path,
            self.created_parent,
            receipt.size,
            &receipt.digest,
            identity,
        );
    }

    fn publish(&mut self, root: &Path) -> Result<(), String> {
        if self.previous.is_none() && !available(root, &self.path)? {
            return Err(format!(
                "Destination already exists: {}",
                self.path.display()
            ));
        }
        self.next.publish(
            &self.path,
            self.previous.as_ref().map(|prior| &prior.observed),
        )?;
        self.committed = true;
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), String> {
        if let Some(prior) = &mut self.previous {
            prior.backup.publish(&self.path, Some(&self.next.receipt))?;
        } else {
            self.next.receipt.verify(&self.path)?;
            crate::engine::package::archive::rename_noreplace(&self.path, &self.next.path)
                .map_err(|error| error.to_string())?;
            self.next.owned = true;
        }
        self.committed = false;
        Ok(())
    }
}

pub(super) fn recover(root: &Path) -> Result<(), String> {
    recovery::restore(root)
}

pub(super) fn publish(
    root: &Path,
    manifest: &[u8],
    writes: &mut [Staged],
    verify: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let pending = (writes.len() > 1)
        .then(|| journal::Pending::begin(root, manifest, writes))
        .transpose()?;
    let result = pending
        .as_ref()
        .map_or(Ok(()), journal::Pending::sync)
        .and_then(|()| writes.iter_mut().try_for_each(|write| write.publish(root)))
        .and_then(|()| {
            writes
                .iter()
                .try_for_each(|write| write.next.receipt.verify(&write.path))
        })
        .and_then(|()| verify())
        .and_then(|()| pending.as_ref().map_or(Ok(()), journal::Pending::finish));
    if let Err(mut error) = result {
        for item in writes.iter_mut().rev().filter(|item| item.committed) {
            if let Err(problem) = item.rollback() {
                let destination = item.path.display();
                error = if let Some(prior) = &mut item.previous {
                    prior.backup.owned = false;
                    format!(
                        "{error}. Already published {destination}; rollback failed: {problem}. Original retained at {}",
                        prior.backup.path.display()
                    )
                } else {
                    format!("{error}. Already published {destination}; cleanup failed: {problem}")
                };
            }
        }
        if let Some(transaction) = pending {
            let rollback = if writes.iter().any(|write| write.committed) {
                Err("Some published paths could not be restored".to_owned())
            } else {
                transaction.finish()
            };
            if let Err(problem) = rollback {
                // The journal is still live. Its exact staged paths must
                // remain available for a retry with the writer lock.
                for item in writes {
                    item.next.owned = false;
                    if let Some(prior) = &mut item.previous {
                        prior.backup.owned = false;
                    }
                }
                return Err(format!("{error}. Pending save preserved. {problem}"));
            }
        }
        return Err(error);
    }
    Ok(())
}
