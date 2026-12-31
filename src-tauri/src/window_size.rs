//! Remembers the window's size on Linux, instead of the window-state plugin.
//!
//! On Wayland, GTK draws the title bar and shadow itself. The size the plugin
//! saves includes them, but setting a size adds them again, so the window
//! grew at every launch until it covered two monitors. GTK's own size leaves
//! them out both ways.
//!
//! A size is also only applied once the event loop runs, so
//! `window_fit::fit_to_work_area` still sees the default size at startup and
//! can't correct a restored one. It is fitted here before it is set.

use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::plugin::{Builder, TauriPlugin};
use tauri::{AppHandle, LogicalSize, Manager, RunEvent, Runtime, WebviewWindow, WindowEvent};
use tauri_plugin_window_state::AppHandleExt;

const FILE: &str = ".window-size.json";
/// Room for a title bar, which GTK's size doesn't include.
const TITLE_BAR: i32 = 48;
/// `minWidth` and `minHeight` in `tauri.conf.json`.
const MIN: Size = Size { width: 720, height: 600 };

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Size {
    width: i32,
    height: i32,
}

/// The last size the window had while it wasn't maximized or fullscreen.
#[derive(Default)]
struct LastSize(Mutex<Option<Size>>);

pub fn plugin<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("window-size")
        .setup(|app, _| {
            app.manage(LastSize::default());
            Ok(())
        })
        .on_window_ready(|window| {
            let w = window.clone();
            window.on_window_event(move |event| {
                if !matches!(event, WindowEvent::Resized(_)) {
                    return;
                }
                let Ok(gtk) = w.gtk_window() else { return };
                let full = gtk.window().is_some_and(|g| {
                    g.state()
                        .intersects(gtk::gdk::WindowState::MAXIMIZED | gtk::gdk::WindowState::FULLSCREEN)
                });
                if full || !gtk.is_visible() {
                    return;
                }
                let (width, height) = gtk.size();
                if let Ok(mut last) = w.state::<LastSize>().0.lock() {
                    *last = Some(Size { width, height });
                }
            });
        })
        .on_event(|app, event| {
            if matches!(event, RunEvent::Exit) {
                save(app);
            }
        })
        .build()
}

fn file<R: Runtime>(app: &AppHandle<R>, name: &str) -> Option<PathBuf> {
    app.path().app_config_dir().ok().map(|d| d.join(name))
}

/// Write the size down. Does nothing if the window was maximized all along.
pub fn save<R: Runtime>(app: &AppHandle<R>) {
    let Some(size) = app.state::<LastSize>().0.lock().ok().and_then(|s| *s) else {
        return;
    };
    let Some(path) = file(app, FILE) else { return };
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, serde_json::to_vec(&size)?));
    if let Err(e) = written {
        eprintln!("[window-size] could not save: {e}");
    }
}

/// Apply the saved size. False if there is none.
pub fn restore<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<bool> {
    let app = window.app_handle();
    let display = window.gtk_window()?.display();
    let saved = file(app, FILE)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .or_else(|| {
            // Up to 0.9.0 the plugin saved it. That size is right on X11 only.
            let wayland = display.type_().name().contains("Wayland");
            let bytes = std::fs::read(file(app, &app.filename())?).ok()?;
            let scale = window.scale_factor().ok()?;
            (!wayland).then(|| old_size(&bytes, scale)).flatten()
        });
    let Some(saved) = saved else { return Ok(false) };

    let areas: Vec<Size> = (0..display.n_monitors())
        .filter_map(|i| display.monitor(i))
        .map(|m| m.workarea())
        .map(|a| Size { width: a.width(), height: a.height() - TITLE_BAR })
        .collect();
    let size = fit(saved, &areas);
    window.set_size(LogicalSize::new(size.width, size.height))?;
    Ok(true)
}

fn old_size(bytes: &[u8], scale: f64) -> Option<Size> {
    let state: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let side = |name| Some((state["main"][name].as_f64()? / scale).round() as i32);
    let size = Size { width: side("width")?, height: side("height")? };
    (size.width > 0 && size.height > 0).then_some(size)
}

/// Keep a size that fits on one of the monitors, or cut it down to the
/// largest. Which monitor the window opens on isn't known yet.
fn fit(size: Size, areas: &[Size]) -> Size {
    let fits = |a: &Size| size.width <= a.width && size.height <= a.height;
    let limit = match areas.iter().max_by_key(|a| i64::from(a.width) * i64::from(a.height)) {
        Some(largest) if !areas.iter().any(fits) => *largest,
        _ => size,
    };
    Size {
        width: size.width.min(limit.width).max(MIN.width),
        height: size.height.min(limit.height).max(MIN.height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: i32, height: i32) -> Size {
        Size { width, height }
    }

    #[test]
    fn a_window_never_spans_two_monitors() {
        let two = [size(1920, 1032), size(1920, 1032)];
        assert_eq!(fit(size(3700, 900), &two), size(1920, 900));
        assert_eq!(fit(size(3700, 2000), &two), size(1920, 1032));
    }

    #[test]
    fn a_size_that_fits_one_monitor_is_kept() {
        let upright = [size(1920, 1032), size(1080, 1872)];
        assert_eq!(fit(size(1000, 1800), &upright), size(1000, 1800));
        assert_eq!(fit(size(1500, 900), &upright), size(1500, 900));
        assert_eq!(fit(size(1500, 900), &[]), size(1500, 900));
    }

    #[test]
    fn a_window_is_never_smaller_than_allowed() {
        assert_eq!(fit(size(100, 100), &[size(1920, 1032)]), MIN);
    }

    #[test]
    fn reads_the_size_an_older_version_saved() {
        let state = br#"{"main":{"width":2560,"height":1520,"x":0}}"#;
        assert_eq!(old_size(state, 2.0), Some(size(1280, 760)));
        assert_eq!(old_size(br#"{"main":{"width":0,"height":0}}"#, 1.0), None);
        assert_eq!(old_size(b"{}", 1.0), None);
    }
}
