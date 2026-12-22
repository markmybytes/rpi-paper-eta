//! Storage seam (plan T0.5, spec §8/§9).
//!
//! All bookmark/schedule/log persistence goes through [`Storage`] so a
//! stripped build can swap flat files for SQLite without redesign. SQLite is
//! the only shipped backend ([`SqliteStorage`]).

mod sqlite;

pub use sqlite::SqliteStorage;

use crate::contracts::schedule::{Bookmark, BookmarkGroup, RefreshLog, Schedule};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("duplicate bookmark group name")]
    UniqueName,
    #[error("record not found")]
    NotFound,
}

/// Synchronous storage operations; every contract struct maps to rows.
#[allow(clippy::missing_errors_doc)]
pub trait Storage {
    fn list_groups(&self) -> Result<Vec<BookmarkGroup>, StorageError>;
    /// `id == 0` inserts a new group (returning the assigned id); otherwise
    /// updates by id.
    fn upsert_group(&mut self, group: &BookmarkGroup) -> Result<BookmarkGroup, StorageError>;
    fn delete_group(&mut self, id: i64) -> Result<(), StorageError>;

    /// `group == None` lists all bookmarks; `Some(id)` filters by group.
    fn list_bookmarks(&self, group: Option<i64>) -> Result<Vec<Bookmark>, StorageError>;
    /// `id == 0` inserts; otherwise updates by id. Timestamps set by storage.
    fn upsert_bookmark(&mut self, bookmark: &Bookmark) -> Result<Bookmark, StorageError>;
    fn delete_bookmark(&mut self, id: i64) -> Result<(), StorageError>;
    fn move_bookmark(
        &mut self,
        id: i64,
        group: Option<i64>,
        ordering: i64,
    ) -> Result<(), StorageError>;

    fn list_schedules(&self) -> Result<Vec<Schedule>, StorageError>;
    /// `id == 0` inserts; otherwise updates by id. Timestamps set by storage.
    fn upsert_schedule(&mut self, schedule: &Schedule) -> Result<Schedule, StorageError>;
    fn delete_schedule(&mut self, id: i64) -> Result<(), StorageError>;

    /// Appends a refresh log row (assigning id and `created_at` if absent);
    /// over 120 rows it purges the oldest 60 (v1 semantic, spec §9).
    fn append_refresh_log(&mut self, log: &RefreshLog) -> Result<i64, StorageError>;

    fn close(&mut self) -> Result<(), StorageError>;
}
