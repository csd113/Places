//! Shared desktop startup, resource admission and CPU work budgets.

pub(crate) mod resources;
pub mod work;

/// Select the native icon group linked into both Windows launchers before
/// SDL registers the window class. Explorer reads the same resource directly.
pub(crate) fn init_desktop() -> Result<sdl3::Sdl, String> {
    #[cfg(windows)]
    for hint in [
        "SDL_WINDOWS_INTRESOURCE_ICON",
        "SDL_WINDOWS_INTRESOURCE_ICON_SMALL",
    ] {
        let _configured = sdl3::hint::set(hint, "1");
    }
    sdl3::init().map_err(|error| format!("Failed to init SDL3: {error}"))
}
