use serde::{Serialize, Serializer};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid filename: {0}")]
    InvalidFilename(String),

    #[error("parse error: {0}")]
    Parse(String),

    #[error("not a supported video file: {0}")]
    NotVideo(String),

    #[error("internal error: {0}")]
    Internal(String),

    #[error("import already running")]
    ImportAlreadyRunning,

    #[error("no import in progress")]
    NoImportRunning,

    #[error("database error: {0}")]
    Db(String),

    /// A path was passed where it must live under the active archive root,
    /// but it doesn't. Surfaced during scans/imports and during the legacy
    /// migration when a stored absolute path can't be relativized.
    #[error("path is outside the active archive: {path}")]
    PathOutsideArchive { path: String },

    /// The archive's SQLite `user_version` is higher than what this build
    /// of Trip Viewer knows how to apply. Almost always means the user
    /// opened the archive on a newer release, then came back to an older
    /// one. Refuse rather than silently risk corruption.
    #[error("archive schema is newer than this app supports (found {found}, this build expects ≤ {expected})")]
    ArchiveSchemaTooNew { found: i32, expected: i32 },

    /// Originals were about to be deleted from a trip whose timelapses are
    /// incomplete, without the user having accepted the loss.
    #[error("not deleted, timelapses are incomplete: {0}")]
    IncompleteTimelapses(String),

    /// Clips tagged Keep were about to be deleted without the user having
    /// accepted it.
    #[error("not deleted, {0} of these segments are marked Keep")]
    KeptClips(usize),

    /// An SD import takes every clip on the card and deletes it there, so it
    /// would do that to the open library's own files.
    #[error("Your library is on the SD card you're importing from (\"{card}\"). Importing moves videos off the card, so the library has to be somewhere else, such as on your computer. Click the folder name above to open or create a library there, then import again. Nothing was changed.")]
    LibraryOnCard { card: String },

    /// The same problem the other way round.
    #[error("The SD card \"{card}\" is inside your library's folder. Click the folder name above to open or create a library somewhere else, then import again. Nothing was changed.")]
    CardInLibrary { card: String },

    /// A command that operates on the active archive was invoked while
    /// no archive is open. The frontend's empty state catches this and
    /// prompts the user to open an archive.
    #[error("no archive is currently open")]
    NoArchiveOpen,
}

impl From<rusqlite::Error> for AppError {
    fn from(err: rusqlite::Error) -> Self {
        AppError::Db(err.to_string())
    }
}

impl From<rusqlite_migration::Error> for AppError {
    fn from(err: rusqlite_migration::Error) -> Self {
        AppError::Db(format!("migration: {err}"))
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}
