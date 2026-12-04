//! Windows handle-relative creation and publication for the LAN package installer.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, RawHandle};

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const DIRECTORY_FILE: u32 = 0x1;
const NON_DIRECTORY_FILE: u32 = 0x40;
const SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const READ_ATTRIBUTES: u32 = 0x80;
const TRAVERSE: u32 = 0x20;
const DELETE: u32 = 0x0001_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const SHARE_READ_WRITE: u32 = 0x3;
const SHARE_ALL: u32 = 0x7;
const REPARSE_POINT: u32 = 0x400;
const FILE_RENAME_INFORMATION: i32 = 10;
const MAX_RENAME_UNITS: usize = 128;
pub(super) const DIRECTORY_ACCESS: u32 = READ_ATTRIBUTES | TRAVERSE | SYNCHRONIZE;

#[derive(Clone, Copy)]
pub(super) enum Disposition {
    Open,
    Create,
    OpenOrCreate,
}

#[derive(Clone, Copy)]
pub(super) enum Object {
    Directory,
    OwnedDirectory,
    InspectDirectory,
    StagingFile,
    RetainedFile,
    CleanupFile,
}

#[repr(C)]
struct UnicodeString {
    bytes: u16,
    capacity: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    size: u32,
    root: RawHandle,
    name: *const UnicodeString,
    flags: u32,
    security_descriptor: *const c_void,
    security_quality: *const c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status_or_pointer: usize,
    information: usize,
}

// FILE_RENAME_INFORMATION uses a BOOLEAN/ULONG union, a pointer-sized
// directory handle and a byte count for its inline UTF-16 leaf.
#[repr(C)]
struct RenameInformation {
    flags: u32,
    root: RawHandle,
    bytes: u32,
    // Extra units cover the native header's trailing padding on 32-bit
    // and 64-bit Windows even at the maximum permitted leaf length.
    leaf: [u16; MAX_RENAME_UNITS.saturating_add(2)],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        file: *mut RawHandle,
        access: u32,
        object: *const ObjectAttributes,
        status: *mut IoStatusBlock,
        allocation_size: *const i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea_buffer: *const c_void,
        ea_length: u32,
    ) -> i32;

    fn NtSetInformationFile(
        file: RawHandle,
        status: *mut IoStatusBlock,
        information: *mut c_void,
        length: u32,
        class: i32,
    ) -> i32;

    fn RtlNtStatusToDosError(status: i32) -> u32;
}

pub(super) fn open(
    parent: &File,
    leaf: &str,
    disposition: Disposition,
    object: Object,
) -> io::Result<File> {
    let units: Vec<u16> = leaf.encode_utf16().collect();
    let size = units
        .len()
        .checked_mul(2)
        .and_then(|bytes| u16::try_from(bytes).ok())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let name = UnicodeString {
        bytes: size,
        capacity: size,
        buffer: units.as_ptr(),
    };
    let attributes = ObjectAttributes {
        size: u32::try_from(std::mem::size_of::<ObjectAttributes>()).map_err(io::Error::other)?,
        root: parent.as_raw_handle(),
        name: &raw const name,
        flags: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        security_descriptor: std::ptr::null(),
        security_quality: std::ptr::null(),
    };
    let (access, share, kind) = match object {
        Object::Directory => (DIRECTORY_ACCESS, SHARE_READ_WRITE, DIRECTORY_FILE),
        Object::OwnedDirectory => (DIRECTORY_ACCESS | DELETE, SHARE_READ_WRITE, DIRECTORY_FILE),
        Object::InspectDirectory => (DIRECTORY_ACCESS, SHARE_ALL, DIRECTORY_FILE),
        Object::StagingFile => (
            GENERIC_READ | GENERIC_WRITE | DELETE | SYNCHRONIZE,
            0,
            NON_DIRECTORY_FILE,
        ),
        Object::RetainedFile => (GENERIC_READ | SYNCHRONIZE, SHARE_ALL, NON_DIRECTORY_FILE),
        Object::CleanupFile => (
            DELETE | READ_ATTRIBUTES | SYNCHRONIZE,
            0,
            NON_DIRECTORY_FILE,
        ),
    };
    let disposition_code = match disposition {
        Disposition::Open => 1,
        Disposition::Create => 2,
        Disposition::OpenOrCreate => 3,
    };
    let mut handle = std::ptr::null_mut();
    let mut status_block = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    // SAFETY: all buffers match their native layouts and remain live for this
    // synchronous call. The only name parsed is a verified relative leaf.
    let status = unsafe {
        NtCreateFile(
            &raw mut handle,
            access,
            &raw const attributes,
            &raw mut status_block,
            std::ptr::null(),
            0,
            share,
            disposition_code,
            kind | SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    nt_result(status)?;
    if handle.is_null() {
        return Err(io::Error::other(
            "Windows did not return a package storage handle",
        ));
    }
    // SAFETY: a successful call returned a new handle owned by this function.
    let file = unsafe { File::from_raw_handle(handle) };
    if file.metadata()?.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other(
            "Package storage must not be a reparse point",
        ));
    }
    Ok(file)
}

/// Renames the exclusively opened staged file within its own directory.
pub(super) fn publish(file: &File, target: &str) -> io::Result<()> {
    super::check_leaf(target).map_err(io::Error::other)?;
    let units = target.encode_utf16();
    let count = units.clone().count();
    let bytes = count
        .checked_mul(std::mem::size_of::<u16>())
        .and_then(|bytes| u32::try_from(bytes).ok())
        .filter(|_| count <= MAX_RENAME_UNITS)
        .ok_or(io::ErrorKind::InvalidInput)?;
    let mut rename = RenameInformation {
        flags: 0,
        root: std::ptr::null_mut(),
        bytes,
        leaf: [0; MAX_RENAME_UNITS.saturating_add(2)],
    };
    for (slot, unit) in rename.leaf.iter_mut().zip(units) {
        *slot = unit;
    }
    let mut status_block = IoStatusBlock {
        status_or_pointer: 0,
        information: 0,
    };
    let length =
        u32::try_from(std::mem::size_of::<RenameInformation>()).map_err(io::Error::other)?;
    // SAFETY: The file was opened with DELETE and synchronous I/O. Both
    // initialized native buffers remain live for the call. A null root and a
    // simple leaf name use the staged file's own directory, and false
    // ReplaceIfExists makes the publication atomic without clobbering.
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &raw mut status_block,
            std::ptr::from_mut(&mut rename).cast(),
            length,
            FILE_RENAME_INFORMATION,
        )
    };
    nt_result(status)
}

fn nt_result(status: i32) -> io::Result<()> {
    if status >= 0_i32 {
        return Ok(());
    }
    // SAFETY: This conversion accepts any returned NT status code.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(
        i32::try_from(error).map_err(io::Error::other)?,
    ))
}
