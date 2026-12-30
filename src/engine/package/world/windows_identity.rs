//! Native identity for one open package on Windows.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle as _, RawHandle};

/// Win32 `FILE_ID_INFO`, including the full file identifier used on `ReFS`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[repr(C)]
pub struct FileId {
    volume_serial: u64,
    identifier: [u8; 16],
}

const FILE_ID_INFO_CLASS: i32 = 18;
const FILE_ID_INFO_SIZE: u32 = 24;
const _: () = assert!(
    std::mem::size_of::<FileId>() == 24,
    "FileId must match the Win32 FILE_ID_INFO layout",
);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        handle: RawHandle,
        class: i32,
        information: *mut std::ffi::c_void,
        size: u32,
    ) -> i32;
}

impl FileId {
    pub fn from_file(file: &File) -> io::Result<Self> {
        let mut identity = Self {
            volume_serial: 0,
            identifier: [0; 16],
        };
        query_file_id(file, &mut identity)?;
        Ok(identity)
    }
}

fn query_file_id(file: &File, identity: &mut FileId) -> io::Result<()> {
    // SAFETY: The borrowed File keeps its handle open. The exclusive output
    // buffer has the size and layout of FILE_ID_INFO and accepts any bit pattern.
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ID_INFO_CLASS,
            std::ptr::from_mut(identity).cast(),
            FILE_ID_INFO_SIZE,
        )
    };
    if success == 0_i32 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
