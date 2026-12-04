//! Handle-pinned ownership for a received, locally validated package.

use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

#[cfg(all(test, unix))]
#[path = "../../tests/received_package_publication.rs"]
mod tests;

/// A startup receipt, held without an open directory handle during solo play.
#[derive(Clone)]
pub struct InstallLocation {
    configured: PathBuf,
    resources: PathBuf,
    canonical: PathBuf,
    identity: platform::Identity,
}

impl InstallLocation {
    pub(crate) fn capture(levels: &Path, resources: &Path) -> Result<Self, String> {
        let installed = fs::canonicalize(resources)
            .map_err(|error| format!("Cannot resolve the installed assets directory: {error}"))?;
        let root = InstallRoot::open_configured(levels, &installed)?;
        Ok(Self {
            configured: levels.to_path_buf(),
            resources: installed,
            identity: root.directory.identity()?,
            canonical: root.path,
        })
    }

    pub(crate) fn open(&self) -> Result<InstallRoot, String> {
        let root = InstallRoot::open_configured(&self.configured, &self.resources)?;
        if root.path != self.canonical || root.directory.identity()? != self.identity {
            return Err("The Places Levels directory changed since startup".into());
        }
        Ok(root)
    }
}

pub struct InstallRoot {
    path: PathBuf,
    directory: platform::Root,
}

impl InstallRoot {
    fn open_configured(path: &Path, resources: &Path) -> Result<Self, String> {
        let actual = fs::symlink_metadata(path)
            .map_err(|error| format!("Cannot inspect the Places Levels directory: {error}"))?;
        if !actual.is_dir() || platform::redirect(&actual) {
            return Err(
                "The configured Places Levels directory cannot be a link or reparse point".into(),
            );
        }
        // Permit normal platform and user aliases for the data directory (for
        // example /var on macOS), without resolving away the final Levels name.
        let parent = path.parent().ok_or("Places Levels has no data directory")?;
        let data = fs::canonicalize(parent)
            .map_err(|error| format!("Cannot resolve the Places data directory: {error}"))?;
        let leaf = path
            .file_name()
            .ok_or("Places Levels has no directory name")?;
        let named = data.join(leaf);
        let directory = platform::Root::open(&named)?;
        let canonical = fs::canonicalize(&named)
            .map_err(|error| format!("Cannot resolve the Places Levels directory: {error}"))?;
        if canonical.parent() != Some(data.as_path())
            || canonical.starts_with(resources)
            || resources.starts_with(&canonical)
        {
            return Err("Places Levels must stay under the configured data directory and outside installed assets".into());
        }
        directory.verify(&canonical)?;
        Ok(Self {
            path: canonical,
            directory,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        self.directory.verify(&self.path)
    }

    pub(crate) fn find(&self, folder: &str, target: &str) -> Result<Option<PathBuf>, String> {
        check_leaf(folder)?;
        check_leaf(target)?;
        self.verify()?;
        let Some(directory) = self.directory.child(&self.path, folder, false)? else {
            return Ok(None);
        };
        let path = self.path.join(folder);
        platform::verify_child(&self.directory, &directory, &path, folder)?;
        let destination = path.join(target);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.is_file() && !platform::redirect(&metadata) => {
                Ok(Some(destination))
            }
            Ok(_) => Err("The multiplayer package destination is not a regular file".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    pub(crate) fn stage(
        &self,
        folder: &str,
        target: &str,
        token: &str,
    ) -> Result<IncomingPackage<'_>, String> {
        check_leaf(folder)?;
        check_leaf(target)?;
        check_leaf(token)?;
        self.verify()?;
        let directory = self
            .directory
            .child(&self.path, folder, true)?
            .ok_or("Missing package installation directory")?;
        let path = self.path.join(folder);
        platform::verify_child(&self.directory, &directory, &path, folder)?;
        let temporary = format!(".{token}.partial");
        let file = platform::create(&directory, &path, &temporary)?;
        Ok(IncomingPackage {
            root: self,
            directory,
            path,
            folder: folder.into(),
            temporary,
            target: target.into(),
            file,
            validated: None,
            published: false,
        })
    }
}

fn check_leaf(name: &str) -> Result<(), String> {
    let mut parts = Path::new(name).components();
    if !matches!(parts.next(), Some(Component::Normal(leaf)) if leaf == name)
        || parts.next().is_some()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err("Package storage requires a portable filename".into());
    }
    Ok(())
}

pub struct IncomingPackage<'a> {
    root: &'a InstallRoot,
    directory: File,
    path: PathBuf,
    folder: String,
    temporary: String,
    target: String,
    file: File,
    validated: Option<FileStamp>,
    published: bool,
}

impl IncomingPackage<'_> {
    pub(crate) const fn file(&mut self) -> &mut File {
        &mut self.file
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.path.join(&self.temporary)
    }

    pub(crate) fn verify(
        &mut self,
        validate: impl FnOnce(&mut File) -> Result<(), String>,
    ) -> Result<(), String> {
        let stamp = FileStamp::read(&self.file)?;
        validate(&mut self.file)?;
        if FileStamp::read(&self.file)? != stamp {
            return Err("The staged package changed while it was being verified".into());
        }
        self.validated = Some(stamp);
        Ok(())
    }

    pub(crate) fn publish(
        mut self,
        check: impl FnOnce() -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        self.root.verify()?;
        platform::verify_child(
            &self.root.directory,
            &self.directory,
            &self.path,
            &self.folder,
        )?;
        if self.validated.as_ref() != Some(&FileStamp::read(&self.file)?) {
            return Err("The staged package changed before publication".into());
        }
        check()?;
        match platform::publish(&self.directory, &self.file, &self.temporary, &self.target) {
            Ok(()) => self.published = true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("Could not publish multiplayer package: {error}")),
        }
        Ok(self.path.join(&self.target))
    }
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileStamp {
    fn read(file: &File) -> Result<Self, String> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        Ok(Self {
            len: metadata.len(),
            modified: metadata.modified().map_err(|error| error.to_string())?,
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

impl Drop for IncomingPackage<'_> {
    fn drop(&mut self) {
        if !self.published
            && let Err(error) = platform::remove(&self.directory, &self.file, &self.temporary)
            && error.kind() != io::ErrorKind::NotFound
        {
            crate::engine::logging::warn(format!(
                "Could not remove owned partial package {}: {error}",
                self.path().display()
            ));
        }
    }
}

#[cfg(unix)]
mod platform {
    use super::{File, Path, fs, io};
    use crate::engine::package::archive::staging::open_trusted_directory;
    use rustix::fs::{self as at, AtFlags, FileType, Mode, OFlags, Stat};
    use std::os::unix::fs::MetadataExt as _;

    const FLAGS: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);

    pub(super) struct Root(File);
    pub(super) type Identity = (u64, u64);

    impl Root {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            open_trusted_directory(path).map(Self)
        }

        pub(super) fn identity(&self) -> Result<Identity, String> {
            let metadata = self.0.metadata().map_err(|error| error.to_string())?;
            Ok((metadata.dev(), metadata.ino()))
        }

        pub(super) fn verify(&self, path: &Path) -> Result<(), String> {
            let current = open_trusted_directory(path)?;
            let expected = at::fstat(&self.0).map_err(|error| error.to_string())?;
            let named = at::fstat(current).map_err(|error| error.to_string())?;
            check_identity(&expected, &named).map_err(|error| error.to_string())
        }

        pub(super) fn child(
            &self,
            _root: &Path,
            name: &str,
            create: bool,
        ) -> Result<Option<File>, String> {
            if create {
                match at::mkdirat(&self.0, name, Mode::RWXU) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            match at::openat(&self.0, name, FLAGS, Mode::empty()) {
                Ok(file) => Ok(Some(File::from(file))),
                Err(rustix::io::Errno::NOENT) if !create => Ok(None),
                Err(error) => Err(format!(
                    "Cannot open the multiplayer package directory: {error}"
                )),
            }
        }
    }

    pub(super) fn verify_child(
        root: &Root,
        child: &File,
        _path: &Path,
        name: &str,
    ) -> Result<(), String> {
        let current = at::fstat(child).map_err(|error| error.to_string())?;
        let named = at::statat(&root.0, name, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|error| error.to_string())?;
        // SAFETY: geteuid has no arguments and returns the process identity.
        let owner = unsafe { libc::geteuid() };
        if current.st_uid != owner
            || Mode::from_raw_mode(current.st_mode).intersects(Mode::WGRP | Mode::WOTH)
        {
            return Err(
                "The multiplayer package directory must be owned and writable only by this user"
                    .into(),
            );
        }
        check_identity(&current, &named).map_err(|error| error.to_string())
    }

    pub(super) fn create(directory: &File, _path: &Path, leaf: &str) -> Result<File, String> {
        at::openat(
            directory,
            leaf,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map(File::from)
        .map_err(|error| format!("Could not stage multiplayer package: {error}"))
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    pub(super) fn publish(
        directory: &File,
        file: &File,
        source: &str,
        target: &str,
    ) -> io::Result<()> {
        verify_file(directory, file, source)?;
        at::renameat_with(
            directory,
            source,
            directory,
            target,
            at::RenameFlags::NOREPLACE,
        )?;
        verify_file(directory, file, target)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub(super) fn publish(
        _directory: &File,
        _file: &File,
        _source: &str,
        _target: &str,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn remove(directory: &File, file: &File, source: &str) -> io::Result<()> {
        verify_file(directory, file, source)?;
        at::unlinkat(directory, source, AtFlags::empty()).map_err(io::Error::from)
    }

    fn verify_file(directory: &File, file: &File, leaf: &str) -> io::Result<()> {
        let expected = at::fstat(file)?;
        let named = at::statat(directory, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
        if expected.st_nlink != 1 || FileType::from_raw_mode(named.st_mode) != FileType::RegularFile
        {
            return Err(io::Error::other(
                "Multiplayer staging file was replaced or linked",
            ));
        }
        check_identity(&expected, &named)
    }

    fn check_identity(expected: &Stat, named: &Stat) -> io::Result<()> {
        if expected.st_dev != named.st_dev || expected.st_ino != named.st_ino {
            return Err(io::Error::other("Package storage identity changed"));
        }
        Ok(())
    }

    pub(super) fn redirect(metadata: &fs::Metadata) -> bool {
        metadata.file_type().is_symlink()
    }
}

#[cfg(windows)]
mod platform {
    use super::{File, Path, fs, io};
    use crate::engine::package::world::windows_identity::FileId;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::{AsRawHandle as _, RawHandle};

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const SHARE_READ_WRITE: u32 = 0x0000_0003;
    const READ_WRITE_DELETE: u32 = 0xC001_0000;

    pub(super) struct Root {
        pinned: Vec<File>,
    }
    pub(super) type Identity = FileId;

    impl Root {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            let mut parents: Vec<_> = path.ancestors().collect();
            parents.reverse();
            let mut pinned = Vec::with_capacity(parents.len());
            for component in parents {
                if component.has_root() {
                    pinned.push(open_directory(component).map_err(|error| error.to_string())?);
                }
            }
            Ok(Self { pinned })
        }

        pub(super) fn verify(&self, path: &Path) -> Result<(), String> {
            let file = self
                .pinned
                .last()
                .ok_or("No pinned Places Levels directory")?;
            verify_named_directory(file, path)
        }

        pub(super) fn identity(&self) -> Result<Identity, String> {
            let file = self
                .pinned
                .last()
                .ok_or("No pinned Places Levels directory")?;
            FileId::from_file(file).map_err(|error| error.to_string())
        }

        pub(super) fn child(
            &self,
            root: &Path,
            name: &str,
            create: bool,
        ) -> Result<Option<File>, String> {
            self.verify(root)?;
            let path = root.join(name);
            if create {
                match fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.to_string()),
                }
            }
            match open_directory(&path) {
                Ok(child) => Ok(Some(child)),
                Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }
    }

    fn open_directory(path: &Path) -> io::Result<File> {
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_dir() || redirect(&metadata) {
            return Err(io::Error::other(
                "Package storage must contain ordinary directories",
            ));
        }
        Ok(file)
    }

    pub(super) fn verify_child(
        _root: &Root,
        child: &File,
        path: &Path,
        _name: &str,
    ) -> Result<(), String> {
        verify_named_directory(child, path)
    }

    fn verify_named_directory(held: &File, path: &Path) -> Result<(), String> {
        let fresh = open_directory(path).map_err(|error| error.to_string())?;
        let before = FileId::from_file(held).map_err(|error| error.to_string())?;
        let named = FileId::from_file(&fresh).map_err(|error| error.to_string())?;
        if before != named {
            return Err("Package storage identity changed".into());
        }
        Ok(())
    }

    pub(super) fn create(_directory: &File, path: &Path, leaf: &str) -> Result<File, String> {
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(READ_WRITE_DELETE)
            .share_mode(0)
            .custom_flags(OPEN_REPARSE_POINT)
            .create_new(true)
            .open(path.join(leaf))
            .map_err(|error| format!("Could not stage multiplayer package: {error}"))
    }

    #[repr(C)]
    struct RenameInfo {
        flags: u32,
        directory: RawHandle,
        bytes: u32,
        leaf: [u16; 128],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetFileInformationByHandle(
            file: RawHandle,
            class: i32,
            buffer: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
    }

    pub(super) fn publish(
        directory: &File,
        file: &File,
        _source: &str,
        target: &str,
    ) -> io::Result<()> {
        let mut info = RenameInfo {
            flags: 0,
            directory: directory.as_raw_handle(),
            bytes: 0,
            leaf: [0; 128],
        };
        for (position, unit) in target.encode_utf16().enumerate() {
            let slot = info
                .leaf
                .get_mut(position)
                .ok_or(io::ErrorKind::InvalidInput)?;
            *slot = unit;
            info.bytes = info.bytes.saturating_add(2);
        }
        set_information(file, 3, &mut info)
    }

    pub(super) fn remove(_directory: &File, file: &File, _source: &str) -> io::Result<()> {
        set_information(file, 4, &mut 1_u8)
    }

    fn set_information<T>(file: &File, class: i32, info: &mut T) -> io::Result<()> {
        let size = u32::try_from(std::mem::size_of::<T>()).map_err(io::Error::other)?;
        // SAFETY: the file and initialized, class-specific buffer remain live
        // for this synchronous Win32 call.
        let changed = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                class,
                std::ptr::from_mut(info).cast(),
                size,
            )
        };
        if changed == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub(super) fn redirect(metadata: &fs::Metadata) -> bool {
        metadata.file_attributes() & 0x400 != 0
    }
}
