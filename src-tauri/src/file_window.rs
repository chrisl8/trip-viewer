//! The system's windows for choosing a folder or file, on Linux. Elsewhere, the
//! page uses the dialog plugin directly (see `src/ipc/dialog.ts`).
//!
//! On Linux, the plugin doesn't say which window the new one belongs to, so a
//! click on the app could hide it. It also crashes the app if the desktop
//! doesn't pass on the chosen path.

use std::path::PathBuf;

use serde::Deserialize;
use tauri::WebviewWindow;

use crate::error::AppError;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Choose {
    Folder,
    File,
    SaveMp4,
}

/// Returns `None` if the user cancels.
#[tauri::command]
pub async fn choose_path(
    window: WebviewWindow,
    choose: Choose,
    title: String,
    suggested_name: Option<String>,
) -> Result<Option<PathBuf>, AppError> {
    #[cfg(target_os = "linux")]
    return linux::choose_path(window, choose, title, suggested_name).await;
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (window, choose, title, suggested_name);
        Err(AppError::Internal("choose_path is only for Linux".into()))
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::cell::RefCell;

    use gtk::prelude::*;
    use gtk::{FileChooserAction, FileChooserNative, FileFilter, ResponseType};
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

    thread_local! {
        /// GTK closes the window when nothing refers to it any more.
        static OPEN: RefCell<Option<FileChooserNative>> = const { RefCell::new(None) };
    }

    enum Answer {
        Chosen(PathBuf),
        Cancelled,
        NoPath,
    }

    pub async fn choose_path(
        window: WebviewWindow,
        choose: Choose,
        title: String,
        suggested_name: Option<String>,
    ) -> Result<Option<PathBuf>, AppError> {
        let (send, mut answer) = tauri::async_runtime::channel(1);
        let parent = window.clone();
        window
            .run_on_main_thread(move || {
                let chooser = build(&parent, choose, &title, suggested_name.as_deref());
                chooser.connect_response(move |chooser, response| {
                    let _ = send.try_send(match (response, chooser.filename()) {
                        (ResponseType::Accept, Some(path)) => Answer::Chosen(path),
                        (ResponseType::Accept, None) => Answer::NoPath,
                        _ => Answer::Cancelled,
                    });
                    OPEN.take();
                });
                chooser.show();
                OPEN.set(Some(chooser));
            })
            .map_err(|e| AppError::Internal(e.to_string()))?;
        Ok(match answer.recv().await {
            Some(Answer::Chosen(path)) => Some(path),
            Some(Answer::NoPath) => {
                window
                    .dialog()
                    .message(
                        "Your desktop didn't tell Trip Viewer what you chose, so nothing was \
                         changed. Please try again, or choose a different folder.",
                    )
                    .title("Trip Viewer")
                    .kind(MessageDialogKind::Error)
                    .show(|_| {});
                None
            }
            Some(Answer::Cancelled) | None => None,
        })
    }

    fn build(
        window: &WebviewWindow,
        choose: Choose,
        title: &str,
        suggested_name: Option<&str>,
    ) -> FileChooserNative {
        let action = match choose {
            Choose::Folder => FileChooserAction::SelectFolder,
            Choose::File => FileChooserAction::Open,
            Choose::SaveMp4 => FileChooserAction::Save,
        };
        let parent = window.gtk_window().ok();
        // Without texts for the buttons, they are in the user's language.
        let chooser = FileChooserNative::new(Some(title), parent.as_ref(), action, None, None);
        chooser.set_modal(true);
        if let Choose::SaveMp4 = choose {
            chooser.set_do_overwrite_confirmation(true);
            let filter = FileFilter::new();
            filter.set_name(Some("MP4 video"));
            filter.add_pattern("*.mp4");
            chooser.add_filter(filter);
        }
        if let Some(name) = suggested_name {
            chooser.set_current_name(name);
        }
        chooser
    }
}
