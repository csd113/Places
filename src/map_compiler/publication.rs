//! Shared editable-input and destination guards, checked again after encoding.
use std::fs;
use std::io::Read as _;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use crate::engine::package::{
    hash,
    project::{CapturedMembers, CapturedSources, SourceFiles},
};
use crate::engine::project::{ProjectFolder, ProjectManifest, read_bounded_file};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct FileIdentity {
    canonical: PathBuf,
    stamp: crate::engine::package::world::PackageFileIdentity,
    hash: String,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

pub(super) fn output_identity(path: &Path) -> Result<Option<FileIdentity>, String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => {
            let canonical = fs::canonicalize(path).map_err(|error| error.to_string())?;
            let ((info, hash), stamp) = super::project::with_verified_file(path, |file| {
                let info = file.metadata().map_err(|error| error.to_string())?;
                let hash = hash::sha256_reader(file.take(info.len().saturating_add(1)))?;
                Ok((info, hash))
            })?;
            // The final name must still be an ordinary file at the original
            // location. A new symlink to the same inode is not an output.
            if metadata.len() != info.len()
                || !path
                    .symlink_metadata()
                    .map_err(|error| error.to_string())?
                    .is_file()
                || fs::canonicalize(path).map_err(|error| error.to_string())? != canonical
            {
                return Err(format!(
                    "{} changed during verification. External work retained.",
                    path.display()
                ));
            }
            Ok(Some(FileIdentity {
                canonical,
                stamp,
                hash,
                #[cfg(unix)]
                device: info.dev(),
                #[cfg(unix)]
                inode: info.ino(),
            }))
        }
        Ok(_) => Err("Package destination must be a regular file, never a symlink".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn destination_path(path: &Path) -> Result<PathBuf, String> {
    if path
        .extension()
        .is_none_or(|extension| extension != "placesmap")
    {
        return Err("Compiler output requires a .placesmap filename".into());
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    Ok(fs::canonicalize(parent)
        .map_err(|e| e.to_string())?
        .join(path.file_name().ok_or("Output has no filename")?))
}

pub(super) struct ProjectInputs {
    input: PathBuf,
    pub folder: ProjectFolder,
    pub files: SourceFiles,
    audio: std::collections::BTreeSet<String>,
    selected_audio: crate::engine::audio::LevelAudio,
}

impl ProjectInputs {
    pub(super) fn capture(
        source: &Path,
        retain: impl Fn(&ProjectManifest, &str) -> bool,
    ) -> Result<(Self, CapturedMembers), String> {
        let (folder, manifest_bytes) = ProjectFolder::open_snapshot(source)?;
        let captured = CapturedSources::capture(
            &folder,
            manifest_bytes,
            retain,
            &super::progress::check_cancelled,
        )?;
        Ok((
            Self {
                input: source.into(),
                folder,
                files: captured.files,
                audio: captured.audio,
                selected_audio: captured.selected_audio,
            },
            captured.members,
        ))
    }

    pub(super) fn member(
        &self,
        id: Option<&str>,
        members: &mut CapturedMembers,
    ) -> Result<super::project::SourceSnapshot, String> {
        let selected = self.folder.manifest().level(id)?;
        let level = members
            .remove(&selected.id)
            .ok_or("Missing captured level")?;
        let bytes = self
            .files
            .get(&selected.source)
            .ok_or("Missing captured level source")?;
        super::project::captured_member(&self.folder, level.into_level(bytes, &self.files)?, bytes)
    }

    pub(super) fn check(&self) -> Result<(), String> {
        crate::engine::loader::validate_installed_audio(self.audio.iter().map(String::as_str))?;
        if !self.selected_audio.is_empty() {
            self.selected_audio
                .validate(crate::engine::paths::assets()?)?;
        }
        if !self.unchanged()? {
            return Err(input_changed());
        }
        super::progress::check_cancelled()
    }

    pub(super) fn unchanged(&self) -> Result<bool, String> {
        CapturedSources::unchanged(
            &self.input,
            &self.folder,
            &self.files,
            &super::progress::check_cancelled,
        )
    }
}

enum Inputs {
    Project(Box<ProjectInputs>),
    Standalone(PathBuf, FileIdentity),
}

pub(super) struct Guard {
    inputs: Inputs,
    destination: Destination,
}

pub(super) struct Destination {
    out: PathBuf,
    canonical: PathBuf,
    original: Option<FileIdentity>,
}

impl Destination {
    const CHANGED: &str =
        "Compiler destination changed during compilation. External work retained.";

    pub(super) fn new(out: &Path) -> Result<Self, String> {
        Ok(Self {
            out: out.into(),
            canonical: destination_path(out)?,
            original: output_identity(out)?,
        })
    }

    fn check_digest(&self) -> Result<(), String> {
        super::progress::check_cancelled()?;
        if destination_path(&self.out)? != self.canonical
            || output_identity(&self.out)? != self.original
        {
            return Err(Self::CHANGED.into());
        }
        Ok(())
    }

    // The full digest precedes the input recheck. Confirm the same file is
    // still named (or still absent) without another archive-sized read.
    fn check_named(&self) -> Result<(), String> {
        let unchanged = match (&self.original, self.out.symlink_metadata()) {
            (Some(original), Ok(info)) => {
                info.is_file() && original.stamp.check_named(&self.out).is_ok()
            }
            (None, Err(error)) => error.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        };
        if !unchanged || destination_path(&self.out)? != self.canonical {
            return Err(Self::CHANGED.into());
        }
        Ok(())
    }

    fn protect_project(&self, inputs: &ProjectInputs) -> Result<(), String> {
        for path in inputs.files.keys() {
            super::progress::check_cancelled()?;
            self.reject_alias(&inputs.folder.resolve(path)?)?;
        }
        Ok(())
    }

    fn reject_alias(&self, source: &Path) -> Result<(), String> {
        reject_alias(source, &self.canonical, self.original.as_ref())
    }
}

impl Guard {
    pub(super) fn capture(
        source: &Path,
        out: &Path,
        retain: impl Fn(&ProjectManifest, &str) -> bool,
    ) -> Result<(Self, CapturedMembers), String> {
        let destination = Destination::new(out)?;
        let (inputs, members) = if super::project::is_project(source) {
            let (inputs, members) = ProjectInputs::capture(source, retain)?;
            destination.protect_project(&inputs)?;
            (Inputs::Project(Box::new(inputs)), members)
        } else {
            let canonical = fs::canonicalize(source).map_err(|e| e.to_string())?;
            destination.reject_alias(&canonical)?;
            let identity = output_identity(&canonical)?.ok_or("Source disappeared")?;
            (
                Inputs::Standalone(source.into(), identity),
                CapturedMembers::new(),
            )
        };
        Ok((
            Self {
                inputs,
                destination,
            },
            members,
        ))
    }

    pub(super) fn project(&self) -> Option<&ProjectInputs> {
        match &self.inputs {
            Inputs::Project(inputs) => Some(inputs),
            Inputs::Standalone(..) => None,
        }
    }

    pub(super) fn member(
        &self,
        selected: Option<&str>,
        members: &mut CapturedMembers,
    ) -> Result<super::project::SourceSnapshot, String> {
        match &self.inputs {
            Inputs::Project(inputs) => inputs.member(selected, members),
            Inputs::Standalone(path, identity) => {
                if selected.is_some() {
                    return Err("--level requires a project folder or places.project.json".into());
                }
                let bytes = read_bounded_file(
                    &identity.canonical,
                    crate::engine::level::MAX_LEVEL_JSON_BYTES,
                )?;
                let snapshot = super::project::standalone(path, &bytes)?;
                if snapshot.source_hash != identity.hash {
                    return Err(input_changed());
                }
                Ok(snapshot)
            }
        }
    }

    pub(super) fn check_assets(&self, assets: &super::AssetInputs) -> Result<(), String> {
        assets.check()?;
        self.destination.check_digest()?;
        self.check_inputs()?;
        assets.check_reads()?;
        self.finish_check()
    }

    pub(super) fn check(&self) -> Result<(), String> {
        self.destination.check_digest()?;
        self.check_inputs()?;
        self.finish_check()
    }

    fn finish_check(&self) -> Result<(), String> {
        if let Some(inputs) = self.project() {
            inputs.folder.ensure_saved()?;
        }
        self.destination.check_named()?;
        super::progress::check_cancelled()
    }

    fn check_inputs(&self) -> Result<(), String> {
        match &self.inputs {
            Inputs::Project(inputs) => {
                inputs.check()?;
                self.destination.protect_project(inputs)?;
            }
            Inputs::Standalone(path, original) => {
                self.destination.reject_alias(path)?;
                if output_identity(&fs::canonicalize(path).map_err(|e| e.to_string())?)?.as_ref()
                    != Some(original)
                {
                    return Err(input_changed());
                }
            }
        }
        super::progress::check_cancelled()
    }
}

fn input_changed() -> String {
    "Editable input changed during compilation; previous output retained".into()
}

fn reject_alias(
    source: &Path,
    destination: &Path,
    output: Option<&FileIdentity>,
) -> Result<(), String> {
    if source == destination || same_output_file(source, output)? {
        return Err("Compiler output aliases an editable input; choose another filename".into());
    }
    Ok(())
}

fn same_output_file(source: &Path, output: Option<&FileIdentity>) -> Result<bool, String> {
    let Some(identity) = output else {
        return Ok(false);
    };
    #[cfg(unix)]
    {
        let metadata = fs::metadata(source).map_err(|e| e.to_string())?;
        Ok(metadata.dev() == identity.device && metadata.ino() == identity.inode)
    }
    #[cfg(not(unix))]
    {
        // Portable conservative fallback when std exposes no stable file ID.
        // An editable JSON/script/image cannot also be a valid compiled ZIP;
        // refusing identical copies is safe as well as protecting hard links.
        Ok(hash::sha256_file(source)? == identity.hash)
    }
}

pub(super) fn check_map_destination(out: &Path, id: &str, package_id: &str) -> Result<(), String> {
    if out.try_exists().map_err(|error| error.to_string())? {
        let previous = super::inspect(out)?;
        if previous.id != id
            || previous.package_id != package_id
            || crate::engine::package::project::inspect(out)?.is_some()
        {
            return Err(
                "Build would overwrite another map/project; choose another filename".into(),
            );
        }
    }
    Ok(())
}
