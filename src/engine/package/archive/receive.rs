//! Handle-pinned ownership for a received, locally validated package.

use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

#[cfg(windows)]
#[path = "receive_windows.rs"]
mod windows;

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
    directory: Arc<platform::Root>,
}

pub const RETAINED_DOWNLOADS: &str = "multiplayer";
const MAX_RETAINED_DIRECTORY_ENTRIES: usize = 4096;
const MAX_RETAINED_ARCHIVES: usize = 64;

fn open_levels(path: &Path) -> Result<(PathBuf, platform::Root), String> {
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
    if canonical.parent() != Some(data.as_path()) {
        return Err("Places Levels must stay under the configured data directory".into());
    }
    directory.verify(&canonical)?;
    Ok((canonical, directory))
}

/// Visits only published digest-named archives in the one persistent LAN
/// directory. The directory and each opened package are handle-relative.
pub fn visit_retained_downloads(
    levels: &Path,
    mut visit: impl FnMut(PathBuf, File) -> Result<bool, String>,
) -> Result<bool, String> {
    let directory_path = levels.join(RETAINED_DOWNLOADS);
    match fs::symlink_metadata(&directory_path) {
        Ok(metadata) if metadata.is_dir() && !platform::redirect(&metadata) => {}
        Ok(_) => return Err("Retained downloads must be in an ordinary directory".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.to_string()),
    }
    let (levels_path, root) = open_levels(levels)?;
    let directory = root
        .child(&levels_path, RETAINED_DOWNLOADS, false)?
        .ok_or("Retained downloads directory disappeared")?;
    let canonical = levels_path.join(RETAINED_DOWNLOADS);
    platform::verify_child(&root, &directory, &canonical, RETAINED_DOWNLOADS)?;
    let mut leaves = Vec::new();
    let entries = fs::read_dir(&canonical).map_err(|error| error.to_string())?;
    for (position, result) in entries.enumerate() {
        if position >= MAX_RETAINED_DIRECTORY_ENTRIES {
            return Err("Retained downloads directory exceeds the catalog entry limit".into());
        }
        crate::engine::resources::checkpoint()?;
        let item = result.map_err(|error| error.to_string())?;
        if let Ok(name) = item.file_name().into_string()
            && is_retained_name(&name)
        {
            leaves.push(name);
        }
    }
    leaves.sort_unstable();
    let mut limited = leaves.len() > MAX_RETAINED_ARCHIVES;
    for leaf in leaves.into_iter().take(MAX_RETAINED_ARCHIVES) {
        if let Ok(file) = platform::open_retained(&directory, &leaf)
            && let Ok(metadata) = file.metadata()
            && metadata.is_file()
            && metadata.len() <= super::MAX_PROJECT_TRANSPORT_BYTES
            && !visit(canonical.join(&leaf), file)?
        {
            limited = true;
            break;
        }
    }
    root.verify(&levels_path)?;
    platform::verify_child(&root, &directory, &canonical, RETAINED_DOWNLOADS)?;
    Ok(limited)
}

fn is_retained_name(name: &str) -> bool {
    name.strip_suffix(".placesmap").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

impl InstallRoot {
    fn open_configured(path: &Path, resources: &Path) -> Result<Self, String> {
        let (canonical, directory) = open_levels(path)?;
        if canonical.starts_with(resources) || resources.starts_with(&canonical) {
            return Err("Places Levels must stay outside installed assets".into());
        }
        Ok(Self {
            path: canonical,
            directory: Arc::new(directory),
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
        self.stage_in(folder, target, token, directory, None)
    }

    pub(crate) fn stage_session(
        &self,
        target: &str,
        token: &str,
    ) -> Result<IncomingPackage<'_>, String> {
        check_leaf(target)?;
        check_leaf(token)?;
        self.verify()?;
        let folder = format!(".multiplayer-session-{token}");
        let directory = self.directory.reserve_child(&folder)?;
        self.stage_in(
            &folder,
            target,
            token,
            directory,
            Some(Arc::clone(&self.directory)),
        )
    }

    fn stage_in(
        &self,
        folder: &str,
        target: &str,
        token: &str,
        handle: File,
        temporary_root: Option<Arc<platform::Root>>,
    ) -> Result<IncomingPackage<'_>, String> {
        let directory = Arc::new(StageDirectory {
            handle,
            path: self.path.join(folder),
            leaf: folder.into(),
            temporary_root,
        });
        platform::verify_child(&self.directory, &directory.handle, &directory.path, folder)?;
        let temporary = format!(".{token}.partial");
        let file = platform::create(&directory.handle, &temporary)?;
        Ok(IncomingPackage {
            root: self,
            file,
            directory,
            temporary,
            target: target.into(),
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
    file: File,
    directory: Arc<StageDirectory>,
    temporary: String,
    target: String,
    validated: Option<FileStamp>,
    published: bool,
}

impl IncomingPackage<'_> {
    pub(crate) const fn file(&mut self) -> &mut File {
        &mut self.file
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.directory.path.join(&self.temporary)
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
    ) -> Result<PublishedPackage, String> {
        self.root.verify()?;
        platform::verify_child(
            &self.root.directory,
            &self.directory.handle,
            &self.directory.path,
            &self.directory.leaf,
        )?;
        if self.validated.as_ref() != Some(&FileStamp::read(&self.file)?) {
            return Err("The staged package changed before publication".into());
        }
        let owned = self
            .directory
            .temporary_root
            .as_ref()
            .map(|_| platform::published_identity(&self.file))
            .transpose()
            .map_err(|error| error.to_string())?;
        check()?;
        match platform::publish(
            &self.directory.handle,
            &self.file,
            &self.temporary,
            &self.target,
        ) {
            Ok(()) => self.published = true,
            Err(error) if owned.is_none() && error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("Could not publish multiplayer package: {error}")),
        }
        let path = self.directory.path.join(&self.target);
        let temporary = owned.map(|ownership| SessionArchive {
            directory: Arc::clone(&self.directory),
            leaf: self.target.clone(),
            ownership,
            path: path.clone(),
        });
        Ok(PublishedPackage { path, temporary })
    }
}

pub struct PublishedPackage {
    pub(crate) path: PathBuf,
    pub(crate) temporary: Option<SessionArchive>,
}

struct StageDirectory {
    handle: File,
    path: PathBuf,
    leaf: String,
    temporary_root: Option<Arc<platform::Root>>,
}

impl Drop for StageDirectory {
    fn drop(&mut self) {
        if let Some(root) = &self.temporary_root
            && let Err(error) = root.remove_directory(&self.handle, &self.leaf)
            && error.kind() != io::ErrorKind::NotFound
        {
            crate::engine::logging::warn(format!(
                "Could not remove owned multiplayer directory {}: {error}",
                self.path.display()
            ));
        }
    }
}

/// Owns only a package published into a directory reserved for this download.
pub struct SessionArchive {
    directory: Arc<StageDirectory>,
    leaf: String,
    ownership: platform::PublishedIdentity,
    path: PathBuf,
}

impl Drop for SessionArchive {
    fn drop(&mut self) {
        if let Err(error) =
            platform::remove_published(&self.directory.handle, &self.leaf, &self.ownership)
            && error.kind() != io::ErrorKind::NotFound
        {
            crate::engine::logging::warn(format!(
                "Could not remove owned multiplayer package {}: {error}",
                self.path.display()
            ));
        }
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
            && let Err(error) =
                platform::remove(&self.directory.handle, &self.file, &self.temporary)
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
    pub(super) type PublishedIdentity = File;

    impl Root {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            open_trusted_directory(path).map(Self)
        }

        pub(super) fn identity(&self) -> Result<Identity, String> {
            file_identity(&self.0).map_err(|error| error.to_string())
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

        pub(super) fn reserve_child(&self, name: &str) -> Result<File, String> {
            at::mkdirat(&self.0, name, Mode::RWXU).map_err(|error| {
                format!("Could not reserve multiplayer session storage: {error}")
            })?;
            at::openat(&self.0, name, FLAGS, Mode::empty())
                .map(File::from)
                .map_err(|error| {
                    format!("Could not open owned multiplayer session storage: {error}")
                })
        }

        pub(super) fn remove_directory(&self, directory: &File, name: &str) -> io::Result<()> {
            check_identity(
                &at::fstat(directory)?,
                &at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?,
            )?;
            at::unlinkat(&self.0, name, AtFlags::REMOVEDIR).map_err(io::Error::from)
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

    pub(super) fn open_retained(directory: &File, leaf: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        at::openat(directory, leaf, flags, Mode::empty())
            .map(File::from)
            .map_err(io::Error::from)
    }

    pub(super) fn create(directory: &File, leaf: &str) -> Result<File, String> {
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

    fn file_identity(file: &File) -> io::Result<Identity> {
        let metadata = file.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }

    pub(super) fn published_identity(file: &File) -> io::Result<PublishedIdentity> {
        // Keep the original inode allocated for the full session. A bare
        // inode number can be reused after a local process unlinks the file.
        file.try_clone()
    }

    pub(super) fn remove_published(
        directory: &File,
        name: &str,
        original: &PublishedIdentity,
    ) -> io::Result<()> {
        remove(directory, original, name)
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
pub(super) fn directory_id(
    path: &Path,
) -> Result<crate::engine::package::world::windows_identity::FileId, String> {
    platform::directory_id(path).map_err(|error| error.to_string())
}

#[cfg(windows)]
mod platform {
    use super::windows::{self, Disposition, Object};
    use super::{File, Path, fs, io};
    use crate::engine::package::world::windows_identity::FileId;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::{AsRawHandle as _, RawHandle};

    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const SHARE_READ_WRITE: u32 = 0x0000_0003;
    const SHARE_ALL: u32 = 0x0000_0007;

    pub(super) struct Root {
        pinned: Vec<File>,
    }
    pub(super) type Identity = FileId;
    pub(super) type PublishedIdentity = FileId;

    impl Root {
        pub(super) fn open(path: &Path) -> Result<Self, String> {
            let mut parents: Vec<_> = path.ancestors().collect();
            parents.reverse();
            let mut pinned = Vec::with_capacity(parents.len());
            for component in parents {
                if component.has_root() {
                    pinned.push(
                        open_directory(component, SHARE_READ_WRITE)
                            .map_err(|error| error.to_string())?,
                    );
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
            let anchor = self.anchor()?;
            let disposition = if create {
                Disposition::OpenOrCreate
            } else {
                Disposition::Open
            };
            match windows::open(anchor, name, disposition, Object::Directory) {
                Ok(child) => Ok(Some(child)),
                Err(error) if error.kind() == io::ErrorKind::NotFound && !create => Ok(None),
                Err(error) => Err(error.to_string()),
            }
        }

        fn anchor(&self) -> Result<&File, String> {
            self.pinned
                .last()
                .ok_or_else(|| "No pinned Places Levels directory".into())
        }

        pub(super) fn reserve_child(&self, name: &str) -> Result<File, String> {
            windows::open(
                self.anchor()?,
                name,
                Disposition::Create,
                Object::OwnedDirectory,
            )
            .map_err(|error| format!("Could not reserve multiplayer session storage: {error}"))
        }

        pub(super) fn remove_directory(&self, directory: &File, name: &str) -> io::Result<()> {
            let parent = self.anchor().map_err(io::Error::other)?;
            let named = windows::open(parent, name, Disposition::Open, Object::InspectDirectory)?;
            if FileId::from_file(directory)? != FileId::from_file(&named)? {
                return Err(io::Error::other(
                    "Owned multiplayer directory identity changed",
                ));
            }
            mark_for_removal(directory)
        }
    }

    pub(super) fn directory_id(path: &Path) -> io::Result<FileId> {
        FileId::from_file(&open_directory(path, SHARE_ALL)?)
    }

    fn open_directory(path: &Path, share: u32) -> io::Result<File> {
        let file = fs::OpenOptions::new()
            .read(true)
            .access_mode(windows::DIRECTORY_ACCESS)
            .share_mode(share)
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
        let fresh = open_directory(path, SHARE_ALL).map_err(|error| error.to_string())?;
        let before = FileId::from_file(held).map_err(|error| error.to_string())?;
        let named = FileId::from_file(&fresh).map_err(|error| error.to_string())?;
        if before != named {
            return Err("Package storage identity changed".into());
        }
        Ok(())
    }

    pub(super) fn open_retained(directory: &File, leaf: &str) -> io::Result<File> {
        windows::open(directory, leaf, Disposition::Open, Object::RetainedFile)
    }

    pub(super) fn create(directory: &File, leaf: &str) -> Result<File, String> {
        windows::open(directory, leaf, Disposition::Create, Object::StagingFile)
            .map_err(|error| format!("Could not stage multiplayer package: {error}"))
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
        _directory: &File,
        file: &File,
        _source: &str,
        target: &str,
    ) -> io::Result<()> {
        windows::publish(file, target)
    }

    pub(super) fn remove(_directory: &File, file: &File, _source: &str) -> io::Result<()> {
        mark_for_removal(file)
    }

    pub(super) fn published_identity(file: &File) -> io::Result<PublishedIdentity> {
        FileId::from_file(file)
    }

    pub(super) fn remove_published(
        directory: &File,
        name: &str,
        expected: &PublishedIdentity,
    ) -> io::Result<()> {
        let file = windows::open(directory, name, Disposition::Open, Object::CleanupFile)?;
        if &published_identity(&file)? != expected {
            return Err(io::Error::other(
                "Owned multiplayer package identity changed",
            ));
        }
        mark_for_removal(&file)
    }

    fn mark_for_removal(file: &File) -> io::Result<()> {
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
