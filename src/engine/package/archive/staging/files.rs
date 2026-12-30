//! Every file begins as an exclusive creation. Cancellation may interrupt
//! writes, so only a sealed file must match its final size and timestamps.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

use super::OwnedStaging;
use crate::engine::package::world::PackageFileIdentity;
use crate::engine::paths::{FileLinks, open_regular};

pub(super) struct Claim {
    id: PackageFileIdentity,
    sealed: bool,
}

impl Claim {
    pub(super) fn check(&self, file: &File) -> Result<(), String> {
        let current = PackageFileIdentity::from_file(file)?;
        if !current.same_file(&self.id) || (self.sealed && self.id != current) {
            return Err("A staged file was replaced or changed. Retaining it.".into());
        }
        Ok(())
    }

    fn open(&self, path: &Path) -> Result<File, String> {
        let file = open_regular(path, FileLinks::Reject).map_err(|error| error.to_string())?;
        self.check(&file)?;
        let _identity = super::super::temporary_identity(path, &file)?;
        Ok(file)
    }
}

pub(super) type Contents = BTreeMap<PathBuf, Claim>;
pub(super) type Inventory = RefCell<Contents>;

impl OwnedStaging {
    fn relative<'a>(&self, path: &'a Path) -> Result<&'a Path, String> {
        let relative = path
            .strip_prefix(&self.path)
            .map_err(|_error| "Invalid staging root")?;
        if relative.file_name().is_none()
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err("Invalid staged filename".into());
        }
        Ok(relative)
    }

    pub(crate) fn create_file(&self, path: &Path) -> Result<File, String> {
        let relative = self.relative(path)?;
        self.check_parent(relative)?;
        let mut files = self.files.borrow_mut();
        if files.contains_key(relative) {
            return Err("A staged record is already reserved".into());
        }
        let file = fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| error.to_string())?;
        let id = PackageFileIdentity::from_file(&file)?;
        let _previous = files.insert(relative.into(), Claim { id, sealed: false });
        Ok(file)
    }

    pub(crate) fn seal(&self, path: &Path, file: &File) -> Result<(), String> {
        let relative = self.relative(path)?;
        let mut files = self.files.borrow_mut();
        let claim = files
            .get_mut(relative)
            .ok_or("Staged file was not created by this job")?;
        claim.check(file)?;
        let _identity = super::super::temporary_identity(path, file)?;
        claim.id = PackageFileIdentity::from_file(file)?;
        claim.sealed = true;
        Ok(())
    }

    pub(crate) fn remove_file(&self, path: &Path) -> Result<(), String> {
        let relative = self.relative(path)?;
        self.check_parent(relative)?;
        let mut files = self.files.borrow_mut();
        let _owned = files
            .get(relative)
            .ok_or("Unrecorded staged file")?
            .open(path)?;
        fs::remove_file(path).map_err(|error| error.to_string())?;
        let _removed = files.remove(relative);
        Ok(())
    }

    pub(crate) fn finish_record(&self, from: &Path, to: &Path) -> Result<(), String> {
        let old = self.relative(from)?;
        let new = self.relative(to)?;
        if old.parent() != new.parent() {
            return Err("A staged record must remain in its original directory".into());
        }
        self.check_parent(old)?;
        let mut files = self.files.borrow_mut();
        if files.contains_key(new) {
            return Err("Duplicate staged record".into());
        }
        let file = files
            .get(old)
            .ok_or("Unrecorded staged record")?
            .open(from)?;
        super::super::rename_noreplace(from, to).map_err(|error| error.to_string())?;
        let _identity = super::super::temporary_identity(to, &file)?;
        let id = PackageFileIdentity::from_file(&file)?;
        let _removed = files.remove(old);
        let _previous = files.insert(new.to_owned(), Claim { id, sealed: true });
        Ok(())
    }

    /// Recovery publishes the whole tree. Declared project paths alone
    /// cannot detect an extra file a concurrent writer slipped into it.
    pub(crate) fn check_recovery(
        &self,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<(), String> {
        self.check()?;
        let expected = self.files.borrow();
        let mut pending = vec![PathBuf::new()];
        let mut entries = 0_usize;
        while let Some(directory) = pending.pop() {
            self.check_directory(&directory)?;
            for result in fs::read_dir(self.path.join(&directory)).map_err(|e| e.to_string())? {
                check()?;
                let item = result.map_err(|e| e.to_string())?;
                let child = directory.join(item.file_name());
                let ty = item.file_type().map_err(|e| e.to_string())?;
                if ty.is_dir() {
                    self.check_directory(&child)?;
                    pending.push(child);
                } else {
                    let claim = expected
                        .get(&child)
                        .filter(|claim| claim.sealed && ty.is_file())
                        .ok_or("Unexpected or unfinished file in recovery staging")?;
                    let _owned = claim.open(&item.path())?;
                    entries = entries.saturating_add(1);
                }
            }
        }
        if entries != expected.len() {
            return Err("Recovery staging is missing a source".into());
        }
        Ok(())
    }

    fn check_parent(&self, relative: &Path) -> Result<(), String> {
        self.check_directory(relative.parent().ok_or("Missing staging parent")?)
    }

    #[cfg(windows)]
    pub(super) fn remove_known_files(&self) -> Result<(), String> {
        for (relative, claim) in self.files.borrow().iter() {
            self.check_parent(relative)?;
            let path = self.path.join(relative);
            let _owned = claim.open(&path)?;
            fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
