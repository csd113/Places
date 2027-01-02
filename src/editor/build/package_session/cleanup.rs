//! The session owns one private directory, the exact files admitted by Open
//! and subsequent confirmed saves. Never adopt extra paths found at teardown.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::editor::document::SavedOutput;
use crate::engine::package::{hash, project::RecoveredSource, world::PackageFileIdentity};
use crate::engine::paths::{FileLinks, open_regular};

const WRITER: &str = ".places-editor-project.lock";

#[derive(Clone)]
pub(super) struct Files(Arc<Mutex<Inventory>>);

struct Inventory {
    root: Option<Directory>,
    directories: BTreeMap<PathBuf, DirectoryId>,
    files: BTreeMap<PathBuf, Receipt>,
    problem: Option<String>,
}

struct Receipt {
    stamp: PackageFileIdentity,
    size: u64,
    digest: String,
}

impl Files {
    pub(super) fn new(work: &Path) -> Result<Self, String> {
        let directory = Directory::open(work).map_err(|error| {
            format!(
                "Could not verify temporary folder {}: {error}",
                work.display()
            )
        })?;
        let identity = directory.identity()?;
        Ok(Self(Arc::new(Mutex::new(Inventory {
            root: Some(directory),
            directories: BTreeMap::from([(work.to_path_buf(), identity)]),
            files: BTreeMap::new(),
            problem: None,
        }))))
    }

    fn inventory(&self) -> Result<MutexGuard<'_, Inventory>, String> {
        self.0.try_lock().map_err(|error| error.to_string())
    }

    pub(super) fn recovered(
        &self,
        project_root: &Path,
        sources: &[RecoveredSource],
    ) -> Result<(), String> {
        let mut inventory = self.inventory()?;
        inventory.problem = Some("Could not verify all recovered files.".into());
        inventory.add_directory(project_root)?;
        for source in sources {
            let relative = Path::new(source.path.as_str());
            let mut parent = project_root.to_path_buf();
            for component in relative.parent().ok_or("Missing recovered file parent")? {
                parent.push(component);
                if !inventory.directories.contains_key(&parent) {
                    inventory.add_directory(&parent)?;
                }
            }
            let path = project_root.join(relative);
            let file = checked_file(&path, source.size)?;
            if PackageFileIdentity::from_file(&file)? != source.stamp {
                return Err(format!(
                    "Recovered file changed before opening: {}",
                    path.display()
                ));
            }
            let _new = inventory.files.insert(
                path,
                Receipt {
                    stamp: source.stamp.clone(),
                    size: source.size,
                    digest: source.digest.clone(),
                },
            );
        }
        inventory.check_names()?;
        // Own the writer lock from its exclusive creation. A lock that was
        // already present, a pending journal or any extra entry is foreign.
        let path = project_root.join(WRITER);
        let lock = inventory.directory(project_root)?.create_writer(&path)?;
        let stamp = PackageFileIdentity::from_file(&lock)?;
        stamp.check_named(&path)?;
        let _new = inventory.files.insert(
            path,
            Receipt {
                stamp,
                size: 0,
                digest: hash::sha256_hex(&[]),
            },
        );
        inventory.problem = None;
        drop(inventory);
        Ok(())
    }

    pub(super) fn remove(&self, work: &Path) -> Result<(), String> {
        if std::thread::panicking() {
            return Err("The editor stopped unexpectedly.".into());
        }
        let mut inventory = self.inventory()?;
        if let Some(error) = &inventory.problem {
            return Err(error.clone());
        }
        drop(inventory.directory(work)?);
        let lock_path = work.join("source").join(WRITER);
        let writer = inventory
            .files
            .get(&lock_path)
            .map(|receipt| {
                let file = receipt.open(&lock_path)?;
                file.try_lock()
                    .map_err(|error| format!("Project is busy: {error}"))?;
                Ok::<_, String>(file)
            })
            .transpose()?;
        inventory.check_names()?;
        for (path, receipt) in &inventory.files {
            receipt.verify(path)?;
        }
        for (path, receipt) in &inventory.files {
            if *path != lock_path {
                inventory.remove_file(path, receipt)?;
            }
        }
        if let Some(receipt) = inventory.files.get(&lock_path) {
            inventory.remove_file(&lock_path, receipt)?;
        }
        drop(writer);
        inventory.remove_directories(work)
    }
}

impl SavedOutput for Files {
    fn published(
        &self,
        path: &Path,
        created_parent: bool,
        size: u64,
        digest: &str,
        identity: Result<PackageFileIdentity, String>,
    ) {
        let Ok(mut inventory) = self.inventory() else {
            // An unrecorded publication also fails the final inventory check.
            return;
        };
        let register = || {
            if created_parent {
                inventory.add_directory(path.parent().ok_or("Missing saved file parent")?)?;
            }
            inventory.record(path, size, digest.to_owned(), identity?)
        };
        if let Err(error) = register() {
            inventory.problem = Some(error);
        }
    }
}

impl Inventory {
    fn directory(&self, path: &Path) -> Result<Directory, String> {
        self.directories
            .get(path)
            .ok_or_else(|| format!("Unknown directory {}", path.display()))?
            .checked(path)
    }

    fn add_directory(&mut self, path: &Path) -> Result<(), String> {
        let parent = path.parent().ok_or("Missing parent folder")?;
        let _parent = self.directory(parent)?;
        if self.directories.contains_key(path) {
            return Err(format!("Replaced folder {}", path.display()));
        }
        let _new = self
            .directories
            .insert(path.to_owned(), Directory::open(path)?.identity()?);
        Ok(())
    }

    fn record(
        &mut self,
        path: &Path,
        size: u64,
        digest: String,
        stamp: PackageFileIdentity,
    ) -> Result<(), String> {
        let parent = path.parent().ok_or("Missing file parent")?;
        let _parent = self.directory(parent)?;
        let file = checked_file(path, size)?;
        if stamp != PackageFileIdentity::from_file(&file)? {
            return Err(format!(
                "Saved file changed after publication: {}",
                path.display()
            ));
        }
        let _previous = self.files.insert(
            path.to_owned(),
            Receipt {
                stamp,
                size,
                digest,
            },
        );
        Ok(())
    }

    fn check_names(&self) -> Result<(), String> {
        for (path, folder) in &self.directories {
            let _directory = folder.checked(path)?;
            for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
                let child = entry.map_err(|error| error.to_string())?.path();
                if !self.directories.contains_key(&child) && !self.files.contains_key(&child) {
                    return Err(format!("Unrecognized item {}", child.display()));
                }
            }
        }
        Ok(())
    }

    fn remove_file(&self, path: &Path, receipt: &Receipt) -> Result<(), String> {
        let parent = path.parent().ok_or("Missing file parent")?;
        let directory = self.directory(parent)?;
        let _owned = receipt.open(path)?;
        directory.remove_child(path, false)
    }

    fn remove_directories(&mut self, work: &Path) -> Result<(), String> {
        // Children sort after their parents. Only remove empty directories.
        while let Some((path, directory)) = self.directories.pop_last() {
            drop(directory.checked(&path)?);
            if path == work {
                drop(self.root.take());
                fs::remove_dir(&path).map_err(|error| error.to_string())?;
            } else {
                let parent = path.parent().ok_or("Missing directory parent")?;
                self.directory(parent)?.remove_child(&path, true)?;
            }
        }
        Ok(())
    }
}

fn checked_file(path: &Path, size: u64) -> Result<File, String> {
    let file = open_regular(path, FileLinks::Reject).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    #[cfg(unix)]
    let linked = {
        use std::os::unix::fs::MetadataExt as _;
        metadata.nlink() != 1
    };
    #[cfg(windows)]
    let linked = {
        use std::os::windows::fs::MetadataExt as _;
        metadata.file_attributes() & 0x400 != 0
    };
    if linked || metadata.len() != size {
        return Err(format!("Changed file {}", path.display()));
    }
    Ok(file)
}

impl Receipt {
    fn open(&self, path: &Path) -> Result<File, String> {
        let file = checked_file(path, self.size)?;
        if PackageFileIdentity::from_file(&file)? != self.stamp {
            return Err(format!("Replaced or modified file {}", path.display()));
        }
        Ok(file)
    }

    fn verify(&self, path: &Path) -> Result<(), String> {
        let file = self.open(path)?;
        if hash::sha256_reader(file.take(self.size))? != self.digest {
            return Err(format!("File contents changed at {}", path.display()));
        }
        Ok(())
    }
}

/// Pin the work root and reopen verified descendants as needed. Deep project
/// hierarchies must not consume a file descriptor per source directory.
#[derive(PartialEq, Eq)]
struct DirectoryId {
    #[cfg(unix)]
    node: (u64, u64),
    #[cfg(windows)]
    node: crate::engine::package::world::windows_identity::FileId,
    created: Option<std::time::SystemTime>,
}

impl DirectoryId {
    fn checked(&self, path: &Path) -> Result<Directory, String> {
        let directory = Directory::open(path)?;
        if directory.identity()? != *self {
            return Err(format!("Replaced folder {}", path.display()));
        }
        Ok(directory)
    }
}

struct Directory(File);

impl Directory {
    fn open(path: &Path) -> Result<Self, String> {
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            let _flags = options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;
            const BACKUP_SEMANTICS: u32 = 0x0200_0000;
            const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            let _flags = options
                .share_mode(3)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT);
        }
        let handle = options
            .read(true)
            .open(path)
            .map_err(|error| error.to_string())?;
        if !handle
            .metadata()
            .map_err(|error| error.to_string())?
            .is_dir()
            || fs::canonicalize(path).map_err(|error| error.to_string())? != path
        {
            return Err(format!("Redirected directory {}", path.display()));
        }
        Ok(Self(handle))
    }

    fn identity(&self) -> Result<DirectoryId, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        let metadata = self.0.metadata().map_err(|error| error.to_string())?;
        Ok(DirectoryId {
            #[cfg(unix)]
            node: (metadata.dev(), metadata.ino()),
            #[cfg(windows)]
            node: crate::engine::package::world::windows_identity::FileId::from_file(&self.0)
                .map_err(|error| error.to_string())?,
            created: metadata.created().ok(),
        })
    }

    fn create_writer(self, path: &Path) -> Result<File, String> {
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, openat};
            let name = path.file_name().ok_or("Missing lock filename")?;
            openat(
                &self.0,
                name,
                OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map(File::from)
            .map_err(|error| error.to_string())
        }
        #[cfg(windows)]
        {
            // Hold the deny-delete directory handle through the path-based operation.
            let result = File::create_new(path);
            drop(self);
            result.map_err(|error| error.to_string())
        }
    }

    fn remove_child(self, path: &Path, directory: bool) -> Result<(), String> {
        #[cfg(unix)]
        {
            use rustix::fs::{AtFlags, unlinkat};
            let name = path.file_name().ok_or("Missing cleanup filename")?;
            let mode = if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            };
            unlinkat(&self.0, name, mode).map_err(|error| error.to_string())
        }
        #[cfg(windows)]
        {
            let result = if directory {
                fs::remove_dir(path)
            } else {
                fs::remove_file(path)
            };
            drop(self);
            result.map_err(|error| error.to_string())
        }
    }
}
