//! What differs when the app runs inside a Flatpak sandbox.

use std::path::Path;

/// ffmpeg from the Flatpak runtime. The sandbox can't run the host's.
pub const RUNTIME_FFMPEG: &str = "/usr/bin/ffmpeg";

pub fn is_flatpak() -> bool {
    cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists()
}

/// The frontend asks this to replace the self-updater, which can't work in
/// a sandbox, with a link to the download page.
#[tauri::command]
pub fn running_in_flatpak() -> bool {
    is_flatpak()
}

/// Move a file to the user's trash. Always use this, not `trash::delete`:
/// in the sandbox that sees the home folder as a separate drive and hides
/// files in `~/.Trash-<uid>`, where the desktop's trash doesn't show them.
/// GLib asks the desktop to do it instead.
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if is_flatpak() {
        use gtk::gio::{prelude::FileExt, Cancellable, File};
        return File::for_path(path)
            .trash(None::<&Cancellable>)
            .map_err(|e| e.to_string());
    }
    trash::delete(path).map_err(|e| e.to_string())
}
