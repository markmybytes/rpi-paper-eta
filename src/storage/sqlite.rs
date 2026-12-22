//! SQLite backend for [`Storage`] (plan T0.5, spec §9).
//!
//! Fresh schema, no migrations. WAL mode + a 5 s `busy_timeout` are set at
//! open so web reads never error while a tick writes.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};

use super::{Storage, StorageError};
use crate::contracts::eta::{EtaFormat, Transport};
use crate::contracts::panel::PanelId;
use crate::contracts::schedule::{
    AspectClass, Bookmark, BookmarkGroup, BookmarkKey, Layout, RefreshLog, Schedule,
};

const SCHEMA: &str = r"
CREATE TABLE IF NOT EXISTS bookmark_groups (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE
);
CREATE TABLE IF NOT EXISTS bookmarks (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    group_id     INTEGER REFERENCES bookmark_groups(id) ON DELETE SET NULL,
    transport    TEXT NOT NULL,
    route_no     TEXT NOT NULL,
    direction    INTEGER NOT NULL,
    service_type TEXT NOT NULL,
    stop_id      TEXT NOT NULL,
    locale       TEXT NOT NULL,
    ordering     INTEGER NOT NULL,
    enabled      INTEGER NOT NULL,
    created_at   INTEGER,
    updated_at   INTEGER
);
CREATE TABLE IF NOT EXISTS schedules (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    cron          TEXT NOT NULL,
    name          TEXT,
    group_id      INTEGER REFERENCES bookmark_groups(id) ON DELETE SET NULL,
    eta_format    TEXT NOT NULL,
    layout        TEXT,
    is_partial    INTEGER NOT NULL,
    partial_cycle INTEGER NOT NULL,
    enabled       INTEGER NOT NULL,
    created_at    INTEGER,
    updated_at    INTEGER
);
CREATE TABLE IF NOT EXISTS refresh_logs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    schedule_id   INTEGER,
    eta_format    TEXT NOT NULL,
    layout        TEXT NOT NULL,
    is_partial    INTEGER NOT NULL,
    error_message TEXT,
    created_at    INTEGER
);
";

pub struct SqliteStorage {
    conn: Option<Connection>,
}

impl SqliteStorage {
    /// Open (creating if absent) a SQLite database and ensure the schema.
    ///
    /// # Errors
    /// Returns [`StorageError::Sqlite`] when the file cannot be opened, WAL /
    /// busy timeout setup fails, or schema creation fails.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StorageError> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(5))?;
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Some(conn) })
    }

    fn conn(&self) -> Result<&Connection, StorageError> {
        self.conn
            .as_ref()
            .ok_or(StorageError::Sqlite(rusqlite::Error::InvalidQuery))
    }

    fn conn_mut(&mut self) -> Result<&mut Connection, StorageError> {
        self.conn
            .as_mut()
            .ok_or(StorageError::Sqlite(rusqlite::Error::InvalidQuery))
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn map_constraint(err: rusqlite::Error) -> StorageError {
    if let rusqlite::Error::SqliteFailure(failure, _) = &err
        && failure.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    {
        return StorageError::UniqueName;
    }
    StorageError::Sqlite(err)
}

fn eta_format_to_db(format: EtaFormat) -> String {
    format.to_string()
}

fn eta_format_from_db(s: &str) -> Option<EtaFormat> {
    match s {
        "absolute" => Some(EtaFormat::Absolute),
        "relative" => Some(EtaFormat::Relative),
        "mixed" => Some(EtaFormat::Mixed),
        _ => None,
    }
}

fn transport_to_db(transport: Transport) -> String {
    transport.to_string()
}

fn transport_from_db(s: &str) -> Option<Transport> {
    Transport::ALL.iter().copied().find(|t| t.to_string() == s)
}

fn aspect_class_from_db(s: &str) -> Option<AspectClass> {
    match s {
        "wide" => Some(AspectClass::Wide),
        "square" => Some(AspectClass::Square),
        "tall" => Some(AspectClass::Tall),
        _ => None,
    }
}

/// `NULL` = auto-resolve; canonical template id `class.format`; override as
/// `override:<panel>.<class>.<format>` (spec §9).
fn layout_to_db(layout: &Layout) -> Option<String> {
    match layout {
        Layout::Auto => None,
        Layout::Canonical { class, format } => Some(format!("{class}.{format}")),
        Layout::OverrideFile {
            panel,
            class,
            format,
        } => Some(format!("override:{}.{class}.{format}", panel.0)),
    }
}

// canonical layout string is "<class>.<format>"; override is
// "override:<panel>.<class>.<format>".
fn layout_from_db_row(s: Option<String>) -> Option<Layout> {
    // Spec §9: NULL layout means auto-resolve (the default layout).
    let Some(s) = s else {
        return Some(Layout::Auto);
    };
    if let Some(rest) = s.strip_prefix("override:") {
        let mut parts = rest.split('.');
        let panel = PanelId(parts.next()?.to_owned());
        let class = aspect_class_from_db(parts.next()?)?;
        let format = eta_format_from_db(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Layout::OverrideFile {
            panel,
            class,
            format,
        })
    } else {
        let mut parts = s.split('.');
        let class = aspect_class_from_db(parts.next()?)?;
        let format = eta_format_from_db(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Layout::Canonical { class, format })
    }
}

fn invalid() -> rusqlite::Error {
    rusqlite::Error::InvalidQuery
}

fn bookmark_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    let transport: String = row.get(2)?;
    let direction: i64 = row.get(4)?;
    Ok(Bookmark {
        id: row.get(0)?,
        group_id: row.get(1)?,
        key: BookmarkKey {
            transport: transport_from_db(&transport).ok_or_else(invalid)?,
            route_no: row.get(3)?,
            direction: u8::try_from(direction).map_err(|_| invalid())?,
            service_type: row.get(5)?,
            stop_id: row.get(6)?,
            locale: row.get(7)?,
        },
        ordering: row.get(8)?,
        enabled: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

const BOOKMARK_COLUMNS: &str = "id, group_id, transport, route_no, direction, service_type, stop_id, locale, ordering, enabled, created_at, updated_at";

fn schedule_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Schedule> {
    let eta_format: String = row.get(4)?;
    let layout: Option<String> = row.get(5)?;
    let partial_cycle: i64 = row.get(7)?;
    Ok(Schedule {
        id: row.get(0)?,
        cron: row.get(1)?,
        name: row.get(2)?,
        group_id: row.get(3)?,
        eta_format: eta_format_from_db(&eta_format).ok_or_else(invalid)?,
        layout: layout_from_db_row(layout).ok_or_else(invalid)?,
        is_partial: row.get(6)?,
        partial_cycle: u32::try_from(partial_cycle).map_err(|_| invalid())?,
        enabled: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

const SCHEDULE_COLUMNS: &str = "id, cron, name, group_id, eta_format, layout, is_partial, partial_cycle, enabled, created_at, updated_at";

impl Storage for SqliteStorage {
    fn list_groups(&self) -> Result<Vec<BookmarkGroup>, StorageError> {
        let conn = self.conn()?;
        let mut stmt = conn.prepare("SELECT id, name FROM bookmark_groups ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            Ok(BookmarkGroup {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn upsert_group(&mut self, group: &BookmarkGroup) -> Result<BookmarkGroup, StorageError> {
        let conn = self.conn_mut()?;
        if group.id == 0 {
            conn.execute(
                "INSERT INTO bookmark_groups (name) VALUES (?1)",
                [&group.name],
            )
            .map_err(map_constraint)?;
            Ok(BookmarkGroup {
                id: conn.last_insert_rowid(),
                name: group.name.clone(),
            })
        } else {
            let changed = conn
                .execute(
                    "UPDATE bookmark_groups SET name = ?1 WHERE id = ?2",
                    params![group.name, group.id],
                )
                .map_err(map_constraint)?;
            if changed == 0 {
                return Err(StorageError::NotFound);
            }
            Ok(group.clone())
        }
    }

    fn delete_group(&mut self, id: i64) -> Result<(), StorageError> {
        let changed = self
            .conn_mut()?
            .execute("DELETE FROM bookmark_groups WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    fn list_bookmarks(&self, group: Option<i64>) -> Result<Vec<Bookmark>, StorageError> {
        let conn = self.conn()?;
        let rows = if let Some(group_id) = group {
            let sql = format!(
                "SELECT {BOOKMARK_COLUMNS} FROM bookmarks WHERE group_id = ?1 ORDER BY ordering, id"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([group_id], bookmark_from_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            let sql = format!("SELECT {BOOKMARK_COLUMNS} FROM bookmarks ORDER BY ordering, id");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], bookmark_from_row)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        Ok(rows)
    }

    fn upsert_bookmark(&mut self, bookmark: &Bookmark) -> Result<Bookmark, StorageError> {
        let now = now_unix();
        let conn = self.conn_mut()?;
        if bookmark.id == 0 {
            conn.execute(
                "INSERT INTO bookmarks (group_id, transport, route_no, direction, service_type, stop_id, locale, ordering, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    bookmark.group_id,
                    transport_to_db(bookmark.key.transport),
                    bookmark.key.route_no,
                    i64::from(bookmark.key.direction),
                    bookmark.key.service_type,
                    bookmark.key.stop_id,
                    bookmark.key.locale,
                    bookmark.ordering,
                    bookmark.enabled,
                    now,
                ],
            )?;
            Ok(Bookmark {
                id: conn.last_insert_rowid(),
                created_at: Some(now),
                updated_at: Some(now),
                ..bookmark.clone()
            })
        } else {
            let changed = conn.execute(
                "UPDATE bookmarks SET group_id = ?1, transport = ?2, route_no = ?3, direction = ?4,
                 service_type = ?5, stop_id = ?6, locale = ?7, ordering = ?8, enabled = ?9,
                 updated_at = ?10 WHERE id = ?11",
                params![
                    bookmark.group_id,
                    transport_to_db(bookmark.key.transport),
                    bookmark.key.route_no,
                    i64::from(bookmark.key.direction),
                    bookmark.key.service_type,
                    bookmark.key.stop_id,
                    bookmark.key.locale,
                    bookmark.ordering,
                    bookmark.enabled,
                    now,
                    bookmark.id,
                ],
            )?;
            if changed == 0 {
                return Err(StorageError::NotFound);
            }
            let created_at: Option<i64> = conn.query_row(
                "SELECT created_at FROM bookmarks WHERE id = ?1",
                [bookmark.id],
                |row| row.get(0),
            )?;
            Ok(Bookmark {
                created_at,
                updated_at: Some(now),
                ..bookmark.clone()
            })
        }
    }

    fn delete_bookmark(&mut self, id: i64) -> Result<(), StorageError> {
        let changed = self
            .conn_mut()?
            .execute("DELETE FROM bookmarks WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    fn move_bookmark(
        &mut self,
        id: i64,
        group: Option<i64>,
        ordering: i64,
    ) -> Result<(), StorageError> {
        let changed = self.conn_mut()?.execute(
            "UPDATE bookmarks SET group_id = ?1, ordering = ?2, updated_at = ?3 WHERE id = ?4",
            params![group, ordering, now_unix(), id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    fn list_schedules(&self) -> Result<Vec<Schedule>, StorageError> {
        let conn = self.conn()?;
        let sql = format!("SELECT {SCHEDULE_COLUMNS} FROM schedules ORDER BY id");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], schedule_from_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn upsert_schedule(&mut self, schedule: &Schedule) -> Result<Schedule, StorageError> {
        let now = now_unix();
        let layout = layout_to_db(&schedule.layout);
        let conn = self.conn_mut()?;
        if schedule.id == 0 {
            conn.execute(
                "INSERT INTO schedules (cron, name, group_id, eta_format, layout, is_partial, partial_cycle, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    schedule.cron,
                    schedule.name,
                    schedule.group_id,
                    eta_format_to_db(schedule.eta_format),
                    layout,
                    schedule.is_partial,
                    i64::from(schedule.partial_cycle),
                    schedule.enabled,
                    now,
                ],
            )?;
            Ok(Schedule {
                id: conn.last_insert_rowid(),
                created_at: Some(now),
                updated_at: Some(now),
                ..schedule.clone()
            })
        } else {
            let changed = conn.execute(
                "UPDATE schedules SET cron = ?1, name = ?2, group_id = ?3, eta_format = ?4,
                 layout = ?5, is_partial = ?6, partial_cycle = ?7, enabled = ?8,
                 updated_at = ?9 WHERE id = ?10",
                params![
                    schedule.cron,
                    schedule.name,
                    schedule.group_id,
                    eta_format_to_db(schedule.eta_format),
                    layout,
                    schedule.is_partial,
                    i64::from(schedule.partial_cycle),
                    schedule.enabled,
                    now,
                    schedule.id,
                ],
            )?;
            if changed == 0 {
                return Err(StorageError::NotFound);
            }
            let created_at: Option<i64> = conn.query_row(
                "SELECT created_at FROM schedules WHERE id = ?1",
                [schedule.id],
                |row| row.get(0),
            )?;
            Ok(Schedule {
                created_at,
                updated_at: Some(now),
                ..schedule.clone()
            })
        }
    }

    fn delete_schedule(&mut self, id: i64) -> Result<(), StorageError> {
        let changed = self
            .conn_mut()?
            .execute("DELETE FROM schedules WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Appends a row and applies the v1 purge semantic (`purge_logs` in
    /// `paper_eta/src/database.py:161`): after the insert, if the table holds
    /// more than 120 rows, delete the oldest 60. The table therefore
    /// oscillates 121 -> 61 -> ... -> 121, not a flat 120-row cap.
    fn append_refresh_log(&mut self, log: &RefreshLog) -> Result<i64, StorageError> {
        let created_at = log.created_at.unwrap_or_else(now_unix);
        let conn = self.conn_mut()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO refresh_logs (schedule_id, eta_format, layout, is_partial, error_message, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                log.schedule_id,
                eta_format_to_db(log.eta_format),
                log.layout,
                log.is_partial,
                log.error_message,
                created_at,
            ],
        )?;
        let id = tx.last_insert_rowid();
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM refresh_logs", [], |r| r.get(0))?;
        if count > 120 {
            tx.execute(
                "DELETE FROM refresh_logs WHERE id IN (
                    SELECT id FROM refresh_logs ORDER BY id ASC LIMIT 60
                 )",
                [],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn close(&mut self) -> Result<(), StorageError> {
        if let Some(conn) = self.conn.take() {
            conn.close().map_err(|(_, err)| StorageError::Sqlite(err))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_db(name: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("paper-eta-storage-tests");
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!(
            "{name}-{}-{}.db",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn sample_bookmark(group_id: Option<i64>) -> Bookmark {
        Bookmark {
            id: 0,
            group_id,
            key: BookmarkKey {
                transport: Transport::Kmb,
                route_no: "1A".into(),
                direction: 1,
                service_type: "1".into(),
                stop_id: "A1B2C3".into(),
                locale: "zh_Hant_HK".into(),
            },
            ordering: 3,
            enabled: true,
            created_at: None,
            updated_at: None,
        }
    }

    #[test]
    fn groups_and_bookmarks_roundtrip() {
        let path = temp_db("roundtrip");
        let mut storage = SqliteStorage::open(&path).unwrap();

        let group = storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Morning".into(),
            })
            .unwrap();
        assert!(group.id > 0);
        // duplicate name errors cleanly
        let dup = storage.upsert_group(&BookmarkGroup {
            id: 0,
            name: "Morning".into(),
        });
        assert!(matches!(dup, Err(StorageError::UniqueName)), "{dup:?}");
        assert_eq!(storage.list_groups().unwrap(), vec![group.clone()]);

        // bookmark insert + read back
        let inserted = storage
            .upsert_bookmark(&sample_bookmark(Some(group.id)))
            .unwrap();
        assert!(inserted.id > 0);
        assert!(inserted.created_at.is_some());
        assert_eq!(inserted.updated_at, inserted.created_at);
        assert_eq!(
            storage.list_bookmarks(None).unwrap(),
            vec![inserted.clone()]
        );
        assert_eq!(
            storage.list_bookmarks(Some(group.id)).unwrap(),
            vec![inserted.clone()]
        );
        assert_eq!(storage.list_bookmarks(Some(group.id + 1)).unwrap(), vec![]);

        // bookmark update keeps id + created_at
        let mut edited = inserted.clone();
        edited.ordering = 9;
        edited.enabled = false;
        let updated = storage.upsert_bookmark(&edited).unwrap();
        assert_eq!(updated.id, inserted.id);
        assert_eq!(updated.ordering, 9);
        assert!(!updated.enabled);
        assert_eq!(updated.created_at, inserted.created_at);

        // move bookmark
        storage.move_bookmark(inserted.id, None, 7).unwrap();
        let moved = &storage.list_bookmarks(None).unwrap()[0];
        assert_eq!(moved.group_id, None);
        assert_eq!(moved.ordering, 7);

        storage.delete_bookmark(inserted.id).unwrap();
        storage.delete_group(group.id).unwrap();
        storage.close().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn schedules_and_refresh_log_roundtrip() {
        let path = temp_db("schedules");
        let mut storage = SqliteStorage::open(&path).unwrap();
        let group = storage
            .upsert_group(&BookmarkGroup {
                id: 0,
                name: "Morning".into(),
            })
            .unwrap();

        let schedule = Schedule {
            id: 0,
            cron: "*/2 * * * *".into(),
            name: Some("Morning".into()),
            group_id: Some(group.id),
            eta_format: EtaFormat::Mixed,
            layout: Layout::Canonical {
                class: AspectClass::Wide,
                format: EtaFormat::Mixed,
            },
            is_partial: true,
            partial_cycle: 5,
            enabled: true,
            created_at: None,
            updated_at: None,
        };
        let inserted_schedule = storage.upsert_schedule(&schedule).unwrap();
        assert!(inserted_schedule.id > 0);
        assert_eq!(
            storage.list_schedules().unwrap(),
            vec![inserted_schedule.clone()]
        );

        // schedule update to override-file layout roundtrips too
        let mut edited_schedule = inserted_schedule.clone();
        edited_schedule.layout = Layout::OverrideFile {
            panel: PanelId("epd3in7".into()),
            class: AspectClass::Wide,
            format: EtaFormat::Mixed,
        };
        let updated_schedule = storage.upsert_schedule(&edited_schedule).unwrap();
        assert_eq!(
            storage.list_schedules().unwrap(),
            vec![updated_schedule.clone()]
        );

        // refresh log append
        let log = RefreshLog {
            id: 0,
            schedule_id: Some(1),
            eta_format: EtaFormat::Absolute,
            layout: "wide.absolute".into(),
            is_partial: false,
            error_message: Some("boom".into()),
            created_at: None,
        };
        let log_id = storage.append_refresh_log(&log).unwrap();
        assert!(log_id > 0);

        storage.delete_schedule(updated_schedule.id).unwrap();
        assert_eq!(storage.list_schedules().unwrap(), vec![]);
        storage.close().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn refresh_logs_purge_oldest_60_on_overflow() {
        let path = temp_db("refresh-log");
        let mut storage = SqliteStorage::open(&path).unwrap();
        let log = RefreshLog {
            id: 0,
            schedule_id: None,
            eta_format: EtaFormat::Mixed,
            layout: "wide.mixed".into(),
            is_partial: false,
            error_message: None,
            created_at: Some(1_760_000_000),
        };
        for _ in 0..150 {
            storage.append_refresh_log(&log).unwrap();
        }
        let conn = storage.conn().unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM refresh_logs", [], |r| r.get(0))
            .unwrap();
        let min_id: i64 = conn
            .query_row("SELECT MIN(id) FROM refresh_logs", [], |r| r.get(0))
            .unwrap();
        let max_id: i64 = conn
            .query_row("SELECT MAX(id) FROM refresh_logs", [], |r| r.get(0))
            .unwrap();
        // purge fires at append #121 (121 -> 61), then 29 more appends -> 90;
        // autoincrement ids 1..=150 -> oldest 60 gone, 61..=150 kept.
        assert_eq!(count, 90);
        assert_eq!(min_id, 61);
        assert_eq!(max_id, 150);
        storage.close().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn layout_auto_roundtrips_via_null_regression() {
        let path = temp_db("layout-auto");
        let mut storage = SqliteStorage::open(&path).unwrap();
        let base = Schedule {
            id: 0,
            cron: "0 * * * *".into(),
            name: None,
            group_id: None,
            eta_format: EtaFormat::Mixed,
            layout: Layout::Auto,
            is_partial: false,
            partial_cycle: 1,
            enabled: true,
            created_at: None,
            updated_at: None,
        };
        let layouts = [
            Layout::Auto,
            Layout::Canonical {
                class: AspectClass::Square,
                format: EtaFormat::Absolute,
            },
            Layout::OverrideFile {
                panel: PanelId("epd3in7".into()),
                class: AspectClass::Wide,
                format: EtaFormat::Mixed,
            },
        ];
        let mut inserted = Vec::new();
        for layout in layouts {
            let saved = storage
                .upsert_schedule(&Schedule {
                    layout: layout.clone(),
                    ..base.clone()
                })
                .unwrap();
            assert_eq!(saved.layout, layout);
            inserted.push(saved);
        }
        // Auto is persisted as SQL NULL (spec §9) and reloads as Auto.
        let raw_auto: Option<String> = storage
            .conn()
            .unwrap()
            .query_row(
                "SELECT layout FROM schedules WHERE id = ?1",
                [inserted[0].id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(raw_auto, None);
        assert_eq!(storage.list_schedules().unwrap(), inserted);
        assert_eq!(inserted[0].layout, Layout::Auto);
        storage.close().unwrap();
        let _ = std::fs::remove_file(&path);
    }
}
