//! The operating system's local display name, used only in LAN advertisements.

use super::{display_character, protocol::COMPUTER_BYTES};

pub(super) fn local() -> String {
    platform::name().map_or_else(String::new, |name| display(&name))
}

fn display(name: &str) -> String {
    let bounded: String = name
        .trim()
        .chars()
        .filter_map(|character| match character {
            '‘' | '’' => Some('\''),
            '–' | '—' => Some('-'),
            printable if display_character(printable) => Some(printable),
            control if control.is_control() => None,
            _ => Some('?'),
        })
        .take(COMPUTER_BYTES)
        .collect();
    if bounded
        .chars()
        .any(|character| character.is_ascii_alphanumeric())
    {
        bounded.trim().to_owned()
    } else {
        String::new()
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;

    const UTF8: u32 = 0x0800_0100;

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyComputerName(
            store: *const c_void,
            encoding: *mut u32,
        ) -> *const c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetCString(
            value: *const c_void,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: *const c_void);
    }

    pub(super) fn name() -> Option<String> {
        // SAFETY: The system store permits a null session and optional encoding output.
        let name = unsafe { SCDynamicStoreCopyComputerName(ptr::null(), ptr::null_mut()) };
        if name.is_null() {
            return None;
        }
        let mut bytes = [0; 1024];
        // SAFETY: The retained CFString is live and the output buffer has the stated capacity.
        let copied = unsafe { CFStringGetCString(name, bytes.as_mut_ptr().cast(), 1024, UTF8) };
        // SAFETY: The Copy result is retained and this is its only release.
        unsafe { CFRelease(name) };
        if copied == 0 {
            return None;
        }
        CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()
            .map(str::to_owned)
    }
}

#[cfg(windows)]
mod platform {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetComputerNameExW(format: i32, buffer: *mut u16, size: *mut u32) -> i32;
    }

    pub(super) fn name() -> Option<String> {
        const PHYSICAL_DNS_HOSTNAME: i32 = 5;
        let mut units = [0; 256];
        let mut size = 256;
        // SAFETY: The fixed buffer holds the number of writable UTF-16 units passed in size.
        let copied =
            unsafe { GetComputerNameExW(PHYSICAL_DNS_HOSTNAME, units.as_mut_ptr(), &raw mut size) };
        if copied == 0_i32 {
            return None;
        }
        String::from_utf16(units.get(..usize::try_from(size).ok()?)?).ok()
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub(super) const fn name() -> Option<String> {
        None
    }
}
