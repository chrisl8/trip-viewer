//! Starts programs that aren't part of the app, such as ffmpeg.
//!
//! An AppImage brings its own libraries, and its start script points
//! `LD_LIBRARY_PATH` and a dozen other variables at them. Programs we start
//! inherit those. With a library that is older than the one they were built
//! with, they quit at once ("symbol lookup error"): on an up-to-date Arch Linux
//! that was ffmpeg and even `sh`, so no timelapse, export or link worked. So
//! always use [`command`], never `Command::new`, for a program of the computer.

use std::ffi::OsStr;
use std::process::Command;

pub(crate) fn command<S: AsRef<OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(program);
    // The installed app has no console, so Windows would show a new one for
    // every console program.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(target_os = "linux")]
    if let Some(appdir) = std::env::var_os("APPDIR").filter(|d| !d.is_empty()) {
        for (name, value) in appimage::changes(std::env::vars_os(), &appdir) {
            match value {
                Some(value) => cmd.env(name, value),
                None => cmd.env_remove(name),
            };
        }
    }
    cmd
}

#[cfg(target_os = "linux")]
mod appimage {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    /// Set by the AppImage's start script whatever they were before. They only
    /// suit the app itself.
    const ONLY_FOR_US: &[&str] = &["GDK_BACKEND", "GTK_THEME"];

    /// What to change in the environment so that nothing in it points into the
    /// AppImage: new values, or `None` to remove a variable. `PATH` stays,
    /// because what is in there can only be missing on the computer.
    pub fn changes(
        vars: impl Iterator<Item = (OsString, OsString)>,
        appdir: &OsStr,
    ) -> Vec<(OsString, Option<OsString>)> {
        let appdir = appdir.as_bytes();
        let appdir = appdir.strip_suffix(b"/").unwrap_or(appdir);
        let ours = |part: &[u8]| {
            part.strip_prefix(appdir).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
        };
        vars.filter_map(|(name, value)| {
            if ONLY_FOR_US.iter().any(|n| name == *n) {
                return Some((name, None));
            }
            if name == "PATH" || name == "APPDIR" || !value.as_bytes().split(|b| *b == b':').any(ours) {
                return None;
            }
            // An empty part would mean the current folder.
            let kept: Vec<&[u8]> = value
                .as_bytes()
                .split(|b| *b == b':')
                .filter(|part| !part.is_empty() && !ours(part))
                .collect();
            let kept = (!kept.is_empty()).then(|| OsString::from_vec(kept.join(&b':')));
            Some((name, kept))
        })
        .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn changed(name: &str, value: &str) -> Option<Option<String>> {
            let vars = [(name.into(), value.into())].into_iter();
            let change = changes(vars, OsStr::new("/tmp/.mount_Trip")).pop()?;
            Some(change.1.map(|v| v.into_string().unwrap()))
        }

        #[test]
        fn nothing_points_into_the_appimage() {
            let app = "/tmp/.mount_Trip";
            // As the start script writes it when the user had none.
            let only_ours = format!("{app}/usr/lib/:{app}/usr/lib/x86_64-linux-gnu/:");
            assert_eq!(changed("LD_LIBRARY_PATH", &only_ours), Some(None));
            assert_eq!(changed("PYTHONHOME", &format!("{app}/usr/")), Some(None));
            assert_eq!(
                changed("XDG_DATA_DIRS", &format!("{app}/usr/share:/usr/share::/opt/share")),
                Some(Some("/usr/share:/opt/share".into()))
            );
        }

        #[test]
        fn what_the_user_set_stays() {
            assert_eq!(changed("LD_LIBRARY_PATH", "/opt/cuda/lib:"), None);
            assert_eq!(changed("HOME", "/tmp/.mount_Trip2/me"), None);
            assert_eq!(changed("PATH", "/tmp/.mount_Trip/usr/bin:/usr/bin"), None);
            assert_eq!(changed("APPDIR", "/tmp/.mount_Trip"), None);
        }
    }
}

/// Opens a web page in the user's browser. The opener plugin would start
/// `xdg-open` with the AppImage's libraries.
#[tauri::command]
pub fn open_link(app: tauri::AppHandle, url: String) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("not a web page: {url}"));
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        let mut child = command("xdg-open").arg(&url).spawn().map_err(|e| e.to_string())?;
        std::thread::spawn(move || child.wait());
        return Ok(());
    }
    use tauri_plugin_opener::OpenerExt;
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}
