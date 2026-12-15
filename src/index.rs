use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OpenFlags};
use serde::Serialize;

use crate::events::{DaemonEvent, EventSendError};
use crate::metadata::{BoxMetadata, Detection, NormalizedBox};
use crate::pipeline::format_utc_timestamp;

pub const INDEX_QUEUE_CAPACITY: usize = 256;

const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(50);
const SCHEMA_VERSION: i64 = 1;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS frames (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    camera_id TEXT NOT NULL,
    filename TEXT NOT NULL,
    raw_filename TEXT,
    timestamp_unix_ns INTEGER NOT NULL,
    timestamp TEXT NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    UNIQUE(camera_id, filename)
);
CREATE INDEX IF NOT EXISTS idx_frames_camera_time
    ON frames(camera_id, timestamp_unix_ns);
CREATE INDEX IF NOT EXISTS idx_frames_time
    ON frames(timestamp_unix_ns);

CREATE TABLE IF NOT EXISTS detections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    frame_id INTEGER NOT NULL REFERENCES frames(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    class_id INTEGER NOT NULL,
    score REAL NOT NULL,
    box_x INTEGER NOT NULL,
    box_y INTEGER NOT NULL,
    box_width INTEGER NOT NULL,
    box_height INTEGER NOT NULL,
    xmin REAL NOT NULL,
    ymin REAL NOT NULL,
    xmax REAL NOT NULL,
    ymax REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_detections_frame ON detections(frame_id);
CREATE INDEX IF NOT EXISTS idx_detections_label ON detections(label);
CREATE INDEX IF NOT EXISTS idx_detections_class ON detections(class_id);
"#;

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedFrame {
    pub camera_id: String,
    pub filename: String,
    pub raw_filename: Option<String>,
    pub timestamp_unix_ns: u64,
    pub timestamp: String,
    pub width: u32,
    pub height: u32,
    pub detections: Vec<Detection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrameSort {
    #[default]
    Newest,
    Oldest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameCursor {
    pub timestamp_unix_ns: u64,
    pub camera_id: String,
    pub filename: String,
    pub sort: FrameSort,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameQuery {
    pub camera_id: Option<String>,
    pub label: Option<String>,
    pub from_unix_ns: Option<u64>,
    pub to_unix_ns: Option<u64>,
    pub limit: usize,
    pub offset: u64,
    pub cursor: Option<FrameCursor>,
    pub sort: FrameSort,
    pub include_total: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameContextQuery {
    pub camera_id: Option<String>,
    pub label: Option<String>,
    pub from_unix_ns: Option<u64>,
    pub to_unix_ns: Option<u64>,
    pub sort: FrameSort,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameContext {
    pub id: i64,
    pub in_result: bool,
    pub position: Option<u64>,
    pub total: u64,
    pub previous: Option<FrameSummary>,
    pub next: Option<FrameSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameFile {
    pub camera_id: String,
    pub filename: String,
    pub raw_filename: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameSummary {
    pub id: i64,
    pub camera_id: String,
    pub filename: String,
    pub raw_filename: Option<String>,
    pub timestamp: String,
    pub timestamp_unix_ns: u64,
    pub width: u32,
    pub height: u32,
    pub detection_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FramePage {
    pub frames: Vec<FrameSummary>,
    pub has_more: bool,
    pub total: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CameraSummary {
    pub camera_id: String,
    pub frame_count: u64,
    pub latest_timestamp: String,
    pub latest_timestamp_unix_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameDetail {
    pub id: i64,
    pub camera_id: String,
    pub filename: String,
    pub raw_filename: Option<String>,
    pub timestamp: String,
    pub timestamp_unix_ns: u64,
    pub width: u32,
    pub height: u32,
    pub detections: Vec<Detection>,
}

const FRAME_SUMMARY_SELECT: &str =
    "SELECT f.id, f.camera_id, f.filename, f.raw_filename, f.timestamp, \
     f.timestamp_unix_ns, f.width, f.height, \
     (SELECT COUNT(*) FROM detections d WHERE d.frame_id = f.id) AS detection_count \
     FROM frames f";

type SummaryParts = (
    i64,
    String,
    String,
    Option<String>,
    String,
    i64,
    i64,
    i64,
    i64,
);

fn summary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SummaryParts> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
        row.get(6)?,
        row.get(7)?,
        row.get(8)?,
    ))
}

fn frame_summary_from_parts(parts: SummaryParts) -> Result<FrameSummary> {
    let (
        id,
        camera_id,
        filename,
        raw_filename,
        timestamp,
        timestamp_unix_ns,
        width,
        height,
        detection_count,
    ) = parts;
    Ok(FrameSummary {
        id,
        camera_id,
        filename,
        raw_filename,
        timestamp,
        timestamp_unix_ns: u64::try_from(timestamp_unix_ns)
            .context("stored frame timestamp is negative")?,
        width: u32::try_from(width).context("stored frame width is out of range")?,
        height: u32::try_from(height).context("stored frame height is out of range")?,
        detection_count: u64::try_from(detection_count)
            .context("stored detection count is negative")?,
    })
}

fn push_frame_filters(
    clauses: &mut Vec<&'static str>,
    values: &mut Vec<Value>,
    camera_id: Option<&str>,
    label: Option<&str>,
    from_unix_ns: Option<u64>,
    to_unix_ns: Option<u64>,
) -> Result<()> {
    if let Some(camera_id) = camera_id {
        clauses.push("f.camera_id = ?");
        values.push(Value::Text(camera_id.to_string()));
    }
    if let Some(label) = label {
        clauses.push("EXISTS (SELECT 1 FROM detections d WHERE d.frame_id = f.id AND d.label = ?)");
        values.push(Value::Text(label.to_string()));
    }
    if let Some(from_unix_ns) = from_unix_ns {
        let from = i64::try_from(from_unix_ns).context("frame query start time is too large")?;
        clauses.push("f.timestamp_unix_ns >= ?");
        values.push(Value::Integer(from));
    }
    if let Some(to_unix_ns) = to_unix_ns {
        let to = i64::try_from(to_unix_ns).context("frame query end time is too large")?;
        clauses.push("f.timestamp_unix_ns <= ?");
        values.push(Value::Integer(to));
    }
    Ok(())
}

fn where_clause(clauses: &[&'static str]) -> String {
    if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    }
}

fn order_by_columns(sort: FrameSort, reverse: bool) -> &'static str {
    match (sort, reverse) {
        (FrameSort::Newest, false) => "f.timestamp_unix_ns DESC, f.camera_id ASC, f.filename ASC",
        (FrameSort::Newest, true) => "f.timestamp_unix_ns ASC, f.camera_id DESC, f.filename DESC",
        (FrameSort::Oldest, false) => "f.timestamp_unix_ns ASC, f.camera_id ASC, f.filename ASC",
        (FrameSort::Oldest, true) => "f.timestamp_unix_ns DESC, f.camera_id DESC, f.filename DESC",
    }
}

fn order_by_clause(sort: FrameSort, reverse: bool) -> String {
    format!(" ORDER BY {}", order_by_columns(sort, reverse))
}

fn cursor_predicate(sort: FrameSort) -> &'static str {
    match sort {
        FrameSort::Newest => {
            "(f.timestamp_unix_ns < ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id > ? OR (f.camera_id = ? AND f.filename > ?))))"
        }
        FrameSort::Oldest => {
            "(f.timestamp_unix_ns > ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id > ? OR (f.camera_id = ? AND f.filename > ?))))"
        }
    }
}

fn context_before_predicate(sort: FrameSort) -> &'static str {
    match sort {
        FrameSort::Newest => {
            "(f.timestamp_unix_ns > ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id < ? OR (f.camera_id = ? AND f.filename < ?))))"
        }
        FrameSort::Oldest => {
            "(f.timestamp_unix_ns < ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id < ? OR (f.camera_id = ? AND f.filename < ?))))"
        }
    }
}

fn context_after_predicate(sort: FrameSort) -> &'static str {
    match sort {
        FrameSort::Newest => {
            "(f.timestamp_unix_ns < ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id > ? OR (f.camera_id = ? AND f.filename > ?))))"
        }
        FrameSort::Oldest => {
            "(f.timestamp_unix_ns > ? OR (f.timestamp_unix_ns = ? AND \
              (f.camera_id > ? OR (f.camera_id = ? AND f.filename > ?))))"
        }
    }
}

pub struct SqliteIndex {
    connection: Connection,
}

impl SqliteIndex {
    pub fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            bail!(
                "index.path must be a SQLite file path, got a directory: {}",
                path.display()
            );
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("cannot create index directory {}", parent.display())
                })?;
            }
        }
        let mut connection = Connection::open(path)
            .with_context(|| format!("cannot open SQLite index {}", path.display()))?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .with_context(|| format!("cannot configure SQLite index {}", path.display()))?;
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL;\n\
                 PRAGMA synchronous = NORMAL;\n\
                 PRAGMA foreign_keys = ON;",
            )
            .with_context(|| format!("cannot configure SQLite index {}", path.display()))?;
        init_schema(&mut connection, path)?;
        Ok(Self { connection })
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        if path.is_dir() {
            bail!(
                "index.path must be a SQLite file path, got a directory: {}",
                path.display()
            );
        }
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .with_context(|| format!("cannot open SQLite index read-only {}", path.display()))?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .with_context(|| format!("cannot configure SQLite index {}", path.display()))?;
        connection
            .execute_batch("PRAGMA query_only = ON;\nPRAGMA foreign_keys = ON;")
            .with_context(|| format!("cannot configure SQLite index {}", path.display()))?;
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .with_context(|| {
                format!("cannot read SQLite index schema version {}", path.display())
            })?;
        if version != SCHEMA_VERSION {
            bail!(
                "unsupported SQLite index schema version {version} in {} (expected {SCHEMA_VERSION})",
                path.display()
            );
        }
        Ok(Self { connection })
    }

    pub fn record_frame(&mut self, frame: &IndexedFrame) -> Result<bool> {
        let timestamp_unix_ns = i64::try_from(frame.timestamp_unix_ns)
            .context("frame timestamp exceeds SQLite INTEGER range")?;
        let width = i64::from(frame.width);
        let height = i64::from(frame.height);
        let tx = self.connection.transaction()?;
        let inserted = tx.execute(
            "INSERT INTO frames \
             (camera_id, filename, raw_filename, timestamp_unix_ns, timestamp, width, height) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(camera_id, filename) DO NOTHING",
            params![
                frame.camera_id,
                frame.filename,
                frame.raw_filename,
                timestamp_unix_ns,
                frame.timestamp,
                width,
                height,
            ],
        )?;
        if inserted == 0 {
            tx.commit()?;
            return Ok(false);
        }
        let frame_id = tx.last_insert_rowid();
        {
            let mut statement = tx.prepare(
                "INSERT INTO detections \
                 (frame_id, label, class_id, score, box_x, box_y, box_width, box_height, \
                  xmin, ymin, xmax, ymax) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?;
            for detection in &frame.detections {
                statement.execute(params![
                    frame_id,
                    detection.label,
                    i64::from(detection.class_id),
                    f64::from(detection.score),
                    i64::from(detection.box_.x),
                    i64::from(detection.box_.y),
                    i64::from(detection.box_.width),
                    i64::from(detection.box_.height),
                    f64::from(detection.normalized_box.xmin),
                    f64::from(detection.normalized_box.ymin),
                    f64::from(detection.normalized_box.xmax),
                    f64::from(detection.normalized_box.ymax),
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn remove_frame(&mut self, camera_id: &str, filename: &str) -> Result<bool> {
        let removed = self.connection.execute(
            "DELETE FROM frames WHERE camera_id = ?1 AND (filename = ?2 OR raw_filename = ?2)",
            params![camera_id, filename],
        )?;
        Ok(removed > 0)
    }

    pub fn frames(&self) -> Result<Vec<IndexedFrame>> {
        let mut statement = self.connection.prepare(
            "SELECT id, camera_id, filename, raw_filename, timestamp_unix_ns, timestamp, \
             width, height FROM frames \
             ORDER BY timestamp_unix_ns, camera_id, filename",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut frames = Vec::new();
        let mut positions = HashMap::new();
        for row in rows {
            let (
                id,
                camera_id,
                filename,
                raw_filename,
                timestamp_unix_ns,
                timestamp,
                width,
                height,
            ) = row?;
            positions.insert(id, frames.len());
            frames.push(IndexedFrame {
                camera_id,
                filename,
                raw_filename,
                timestamp_unix_ns: u64::try_from(timestamp_unix_ns)
                    .context("stored frame timestamp is negative")?,
                timestamp,
                width: u32::try_from(width).context("stored frame width is out of range")?,
                height: u32::try_from(height).context("stored frame height is out of range")?,
                detections: Vec::new(),
            });
        }

        let mut statement = self.connection.prepare(
            "SELECT frame_id, label, class_id, score, box_x, box_y, box_width, box_height, \
             xmin, ymin, xmax, ymax FROM detections ORDER BY id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, f64>(8)?,
                row.get::<_, f64>(9)?,
                row.get::<_, f64>(10)?,
                row.get::<_, f64>(11)?,
            ))
        })?;
        for row in rows {
            let (
                frame_id,
                label,
                class_id,
                score,
                box_x,
                box_y,
                box_width,
                box_height,
                xmin,
                ymin,
                xmax,
                ymax,
            ) = row?;
            let Some(position) = positions.get(&frame_id).copied() else {
                continue;
            };
            frames[position].detections.push(Detection {
                label,
                class_id: u32::try_from(class_id)
                    .context("stored detection class_id is out of range")?,
                score: score as f32,
                box_: BoxMetadata {
                    x: u32::try_from(box_x).context("stored detection box_x is out of range")?,
                    y: u32::try_from(box_y).context("stored detection box_y is out of range")?,
                    width: u32::try_from(box_width)
                        .context("stored detection box_width is out of range")?,
                    height: u32::try_from(box_height)
                        .context("stored detection box_height is out of range")?,
                },
                normalized_box: NormalizedBox {
                    xmin: xmin as f32,
                    ymin: ymin as f32,
                    xmax: xmax as f32,
                    ymax: ymax as f32,
                },
            });
        }
        Ok(frames)
    }

    pub fn query_frames(&self, query: &FrameQuery) -> Result<FramePage> {
        if query.limit == 0 {
            bail!("frame query limit must be positive");
        }
        if let (Some(from), Some(to)) = (query.from_unix_ns, query.to_unix_ns) {
            if from > to {
                bail!("frame query start time must not exceed end time");
            }
        }
        if query.cursor.is_some() && query.offset != 0 {
            bail!("frame query cursor and offset are mutually exclusive");
        }
        if let Some(cursor) = &query.cursor {
            if cursor.sort != query.sort {
                bail!("frame query cursor sort does not match the requested sort");
            }
        }
        let fetch_limit = query
            .limit
            .checked_add(1)
            .context("frame query limit is too large")?;
        let limit = i64::try_from(fetch_limit).context("frame query limit is too large")?;
        let mut filter_clauses: Vec<&'static str> = Vec::new();
        let mut filter_values: Vec<Value> = Vec::new();
        push_frame_filters(
            &mut filter_clauses,
            &mut filter_values,
            query.camera_id.as_deref(),
            query.label.as_deref(),
            query.from_unix_ns,
            query.to_unix_ns,
        )?;

        let total = if query.include_total {
            Some(self.count_filtered_frames(&filter_clauses, &filter_values)?)
        } else {
            None
        };

        let mut clauses = filter_clauses.clone();
        let mut values = filter_values.clone();
        if let Some(cursor) = &query.cursor {
            let timestamp = i64::try_from(cursor.timestamp_unix_ns)
                .context("frame cursor timestamp is too large")?;
            clauses.push(cursor_predicate(query.sort));
            values.push(Value::Integer(timestamp));
            values.push(Value::Integer(timestamp));
            values.push(Value::Text(cursor.camera_id.clone()));
            values.push(Value::Text(cursor.camera_id.clone()));
            values.push(Value::Text(cursor.filename.clone()));
        }
        let mut statement = self.connection.prepare(&format!(
            "{FRAME_SUMMARY_SELECT}{}{} LIMIT ?{}",
            where_clause(&clauses),
            order_by_clause(query.sort, false),
            if query.cursor.is_none() {
                " OFFSET ?"
            } else {
                ""
            }
        ))?;
        values.push(Value::Integer(limit));
        if query.cursor.is_none() {
            let offset = i64::try_from(query.offset).context("frame query offset is too large")?;
            values.push(Value::Integer(offset));
        }
        let rows = statement.query_map(params_from_iter(values.iter()), summary_row)?;
        let mut frames = Vec::new();
        for row in rows {
            let parts = row?;
            frames.push(frame_summary_from_parts(parts)?);
        }
        let has_more = frames.len() > query.limit;
        if has_more {
            frames.truncate(query.limit);
        }
        Ok(FramePage {
            frames,
            has_more,
            total,
        })
    }

    pub fn frame_context(
        &self,
        id: i64,
        query: &FrameContextQuery,
    ) -> Result<Option<FrameContext>> {
        if let (Some(from), Some(to)) = (query.from_unix_ns, query.to_unix_ns) {
            if from > to {
                bail!("frame context start time must not exceed end time");
            }
        }
        let target = self.connection.query_row(
            "SELECT camera_id, filename, timestamp_unix_ns FROM frames WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        );
        let (camera_id, filename, timestamp) = match target {
            Ok(target) => target,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let timestamp_unix_ns =
            u64::try_from(timestamp).context("stored frame timestamp is negative")?;
        let mut filter_clauses: Vec<&'static str> = Vec::new();
        let mut filter_values: Vec<Value> = Vec::new();
        push_frame_filters(
            &mut filter_clauses,
            &mut filter_values,
            query.camera_id.as_deref(),
            query.label.as_deref(),
            query.from_unix_ns,
            query.to_unix_ns,
        )?;
        let total = self.count_filtered_frames(&filter_clauses, &filter_values)?;

        let mut membership_clauses = filter_clauses.clone();
        let mut membership_values = filter_values.clone();
        membership_clauses.push("f.id = ?");
        membership_values.push(Value::Integer(id));
        let in_result = self.count_filtered_frames(&membership_clauses, &membership_values)? == 1;
        if !in_result {
            return Ok(Some(FrameContext {
                id,
                in_result: false,
                position: None,
                total,
                previous: None,
                next: None,
            }));
        }

        let timestamp_i64 =
            i64::try_from(timestamp_unix_ns).context("frame context timestamp is too large")?;
        let before_values = || {
            vec![
                Value::Integer(timestamp_i64),
                Value::Integer(timestamp_i64),
                Value::Text(camera_id.clone()),
                Value::Text(camera_id.clone()),
                Value::Text(filename.clone()),
            ]
        };
        let mut before_clauses = filter_clauses.clone();
        before_clauses.push(context_before_predicate(query.sort));
        let mut before_params = filter_values.clone();
        before_params.extend(before_values());
        let before = self.count_filtered_frames(&before_clauses, &before_params)?;

        let previous = self.query_context_neighbor(
            &filter_clauses,
            &filter_values,
            context_before_predicate(query.sort),
            before_values(),
            query.sort,
            true,
        )?;
        let next = self.query_context_neighbor(
            &filter_clauses,
            &filter_values,
            context_after_predicate(query.sort),
            before_values(),
            query.sort,
            false,
        )?;
        Ok(Some(FrameContext {
            id,
            in_result: true,
            position: Some(before.saturating_add(1)),
            total,
            previous,
            next,
        }))
    }

    fn count_filtered_frames(&self, clauses: &[&'static str], values: &[Value]) -> Result<u64> {
        let sql = format!("SELECT COUNT(*) FROM frames f{}", where_clause(clauses));
        let count: i64 =
            self.connection
                .query_row(&sql, params_from_iter(values.iter()), |row| row.get(0))?;
        u64::try_from(count).context("stored frame count is negative")
    }

    fn query_context_neighbor(
        &self,
        filter_clauses: &[&'static str],
        filter_values: &[Value],
        neighbor_predicate: &'static str,
        neighbor_values: Vec<Value>,
        sort: FrameSort,
        reverse: bool,
    ) -> Result<Option<FrameSummary>> {
        let mut clauses = filter_clauses.to_vec();
        clauses.push(neighbor_predicate);
        let mut values = filter_values.to_vec();
        values.extend(neighbor_values);
        let sql = format!(
            "{FRAME_SUMMARY_SELECT}{} ORDER BY {} LIMIT 1",
            where_clause(&clauses),
            order_by_columns(sort, reverse)
        );
        let mut statement = self.connection.prepare(&sql)?;
        let mut rows = statement.query_map(params_from_iter(values.iter()), summary_row)?;
        match rows.next() {
            Some(row) => {
                let parts = row?;
                Ok(Some(frame_summary_from_parts(parts)?))
            }
            None => Ok(None),
        }
    }

    pub fn frame_detail(&self, id: i64) -> Result<Option<FrameDetail>> {
        let mut statement = self.connection.prepare(
            "SELECT f.id, f.camera_id, f.filename, f.raw_filename, f.timestamp, \
             f.timestamp_unix_ns, f.width, f.height, \
             d.label, d.class_id, d.score, d.box_x, d.box_y, d.box_width, d.box_height, \
             d.xmin, d.ymin, d.xmax, d.ymax \
             FROM frames f LEFT JOIN detections d ON d.frame_id = f.id \
             WHERE f.id = ?1 ORDER BY d.id",
        )?;
        let mut rows = statement.query([id])?;
        let mut detail: Option<FrameDetail> = None;
        while let Some(row) = rows.next()? {
            let frame_id: i64 = row.get(0)?;
            if detail.is_none() {
                let timestamp_unix_ns: i64 = row.get(5)?;
                let width: i64 = row.get(6)?;
                let height: i64 = row.get(7)?;
                detail = Some(FrameDetail {
                    id: frame_id,
                    camera_id: row.get(1)?,
                    filename: row.get(2)?,
                    raw_filename: row.get(3)?,
                    timestamp: row.get(4)?,
                    timestamp_unix_ns: u64::try_from(timestamp_unix_ns)
                        .context("stored frame timestamp is negative")?,
                    width: u32::try_from(width).context("stored frame width is out of range")?,
                    height: u32::try_from(height).context("stored frame height is out of range")?,
                    detections: Vec::new(),
                });
            }
            let label: Option<String> = row.get(8)?;
            let Some(label) = label else {
                continue;
            };
            let class_id: i64 = row.get(9)?;
            let score: f64 = row.get(10)?;
            let box_x: i64 = row.get(11)?;
            let box_y: i64 = row.get(12)?;
            let box_width: i64 = row.get(13)?;
            let box_height: i64 = row.get(14)?;
            let xmin: f64 = row.get(15)?;
            let ymin: f64 = row.get(16)?;
            let xmax: f64 = row.get(17)?;
            let ymax: f64 = row.get(18)?;
            let detection = Detection {
                label,
                class_id: u32::try_from(class_id)
                    .context("stored detection class_id is out of range")?,
                score: score as f32,
                box_: BoxMetadata {
                    x: u32::try_from(box_x).context("stored detection box_x is out of range")?,
                    y: u32::try_from(box_y).context("stored detection box_y is out of range")?,
                    width: u32::try_from(box_width)
                        .context("stored detection box_width is out of range")?,
                    height: u32::try_from(box_height)
                        .context("stored detection box_height is out of range")?,
                },
                normalized_box: NormalizedBox {
                    xmin: xmin as f32,
                    ymin: ymin as f32,
                    xmax: xmax as f32,
                    ymax: ymax as f32,
                },
            };
            if let Some(detail) = detail.as_mut() {
                detail.detections.push(detection);
            }
        }
        Ok(detail)
    }

    pub fn frame_file(&self, id: i64) -> Result<Option<FrameFile>> {
        let mut statement = self
            .connection
            .prepare("SELECT camera_id, filename, raw_filename FROM frames WHERE id = ?1")?;
        let mut rows = statement.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some(FrameFile {
            camera_id: row.get(0)?,
            filename: row.get(1)?,
            raw_filename: row.get(2)?,
        }))
    }

    pub fn frame_count(&self) -> Result<u64> {
        let count: i64 = self
            .connection
            .query_row("SELECT COUNT(*) FROM frames", [], |row| row.get(0))?;
        u64::try_from(count).context("stored frame count is negative")
    }

    pub fn detection_count(&self) -> Result<u64> {
        let count: i64 =
            self.connection
                .query_row("SELECT COUNT(*) FROM detections", [], |row| row.get(0))?;
        u64::try_from(count).context("stored detection count is negative")
    }

    pub fn camera_summaries(&self) -> Result<Vec<CameraSummary>> {
        let mut statement = self.connection.prepare(
            "SELECT f.camera_id, COUNT(*) AS frame_count, \
             (SELECT f2.timestamp FROM frames f2 \
              WHERE f2.camera_id = f.camera_id \
              ORDER BY f2.timestamp_unix_ns DESC, f2.filename DESC LIMIT 1) AS latest_timestamp, \
             MAX(f.timestamp_unix_ns) AS latest_timestamp_unix_ns \
             FROM frames f GROUP BY f.camera_id ORDER BY f.camera_id ASC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        let mut cameras = Vec::new();
        for row in rows {
            let (camera_id, frame_count, latest_timestamp, latest_timestamp_unix_ns) = row?;
            cameras.push(CameraSummary {
                camera_id,
                frame_count: u64::try_from(frame_count)
                    .context("stored camera frame count is negative")?,
                latest_timestamp,
                latest_timestamp_unix_ns: u64::try_from(latest_timestamp_unix_ns)
                    .context("stored camera timestamp is negative")?,
            });
        }
        Ok(cameras)
    }

    pub fn labels(&self) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT DISTINCT label FROM detections ORDER BY label ASC")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        let mut labels = Vec::new();
        for row in rows {
            labels.push(row?);
        }
        Ok(labels)
    }

    pub fn checkpoint(&mut self) -> Result<()> {
        self.connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}

fn init_schema(connection: &mut Connection, path: &Path) -> Result<()> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .with_context(|| format!("cannot read SQLite index schema version {}", path.display()))?;
    match version {
        0 => {
            let tx = connection
                .transaction()
                .with_context(|| format!("cannot initialize SQLite index {}", path.display()))?;
            tx.execute_batch(SCHEMA_SQL)
                .with_context(|| format!("cannot create SQLite index schema {}", path.display()))?;
            tx.pragma_update(None, "user_version", SCHEMA_VERSION)
                .with_context(|| {
                    format!("cannot set SQLite index schema version {}", path.display())
                })?;
            tx.commit()
                .with_context(|| format!("cannot commit SQLite index schema {}", path.display()))?;
            Ok(())
        }
        SCHEMA_VERSION => Ok(()),
        other => bail!(
            "unsupported SQLite index schema version {other} in {} (expected {SCHEMA_VERSION})",
            path.display()
        ),
    }
}

fn timestamp_text(timestamp_unix_ns: u64) -> Result<String> {
    let time = UNIX_EPOCH
        .checked_add(Duration::from_nanos(timestamp_unix_ns))
        .context("frame timestamp is out of range")?;
    Ok(format_utc_timestamp(time))
}

#[derive(Debug, Default)]
struct CounterInner {
    queued: AtomicU64,
    dropped_full: AtomicU64,
    dropped_disconnected: AtomicU64,
    frames_indexed: AtomicU64,
    detections_indexed: AtomicU64,
    frames_removed: AtomicU64,
    errors: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexCountersSnapshot {
    pub queued: u64,
    pub dropped_total: u64,
    pub dropped_full: u64,
    pub dropped_disconnected: u64,
    pub frames_indexed: u64,
    pub detections_indexed: u64,
    pub frames_removed: u64,
    pub errors: u64,
}

#[derive(Clone)]
pub struct IndexHandle {
    sender: SyncSender<IndexCommand>,
    counters: Arc<CounterInner>,
}

impl IndexHandle {
    pub fn submit(&self, event: &DaemonEvent) {
        match event {
            DaemonEvent::FrameSaved {
                camera_id,
                filename,
                raw_filename,
                timestamp_unix_ns,
                width,
                height,
                detections,
            } => {
                let _ = self.try_send(IndexCommand::RecordFrame(FrameInput {
                    camera_id: camera_id.clone(),
                    filename: filename.clone(),
                    raw_filename: raw_filename.clone(),
                    timestamp_unix_ns: *timestamp_unix_ns,
                    width: *width,
                    height: *height,
                    detections: detections.clone(),
                }));
            }
            DaemonEvent::FramePruned {
                camera_id,
                filename,
            } => {
                let _ = self.try_send(IndexCommand::RemoveFrame {
                    camera_id: camera_id.clone(),
                    filename: filename.clone(),
                });
            }
            _ => {}
        }
    }

    fn try_send(&self, command: IndexCommand) -> Result<(), EventSendError> {
        match self.sender.try_send(command) {
            Ok(()) => {
                self.counters.queued.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(mpsc::TrySendError::Full(_)) => {
                self.counters.dropped_full.fetch_add(1, Ordering::Relaxed);
                Err(EventSendError::Full)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.counters
                    .dropped_disconnected
                    .fetch_add(1, Ordering::Relaxed);
                Err(EventSendError::Disconnected)
            }
        }
    }

    pub fn counters(&self) -> IndexCountersSnapshot {
        let dropped_full = self.counters.dropped_full.load(Ordering::Relaxed);
        let dropped_disconnected = self.counters.dropped_disconnected.load(Ordering::Relaxed);
        IndexCountersSnapshot {
            queued: self.counters.queued.load(Ordering::Relaxed),
            dropped_total: dropped_full.saturating_add(dropped_disconnected),
            dropped_full,
            dropped_disconnected,
            frames_indexed: self.counters.frames_indexed.load(Ordering::Relaxed),
            detections_indexed: self.counters.detections_indexed.load(Ordering::Relaxed),
            frames_removed: self.counters.frames_removed.load(Ordering::Relaxed),
            errors: self.counters.errors.load(Ordering::Relaxed),
        }
    }
}

struct FrameInput {
    camera_id: String,
    filename: String,
    raw_filename: Option<String>,
    timestamp_unix_ns: u64,
    width: u32,
    height: u32,
    detections: Vec<Detection>,
}

enum IndexCommand {
    RecordFrame(FrameInput),
    RemoveFrame { camera_id: String, filename: String },
}

pub struct IndexService {
    handle: IndexHandle,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl IndexService {
    pub fn start(path: &Path) -> Result<Self> {
        Self::start_with_capacity(path, INDEX_QUEUE_CAPACITY)
    }

    fn start_with_capacity(path: &Path, capacity: usize) -> Result<Self> {
        let index = SqliteIndex::open(path)
            .with_context(|| format!("cannot open SQLite index {}", path.display()))?;
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let counters = Arc::new(CounterInner::default());
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_counters = Arc::clone(&counters);
        let thread_path = path.to_path_buf();
        let worker = thread::Builder::new()
            .name("pharus-index".to_string())
            .spawn(move || {
                run_index_worker(index, receiver, thread_stop, thread_counters, &thread_path)
            })
            .with_context(|| {
                format!(
                    "cannot spawn the SQLite index thread for {}",
                    path.display()
                )
            })?;
        Ok(Self {
            handle: IndexHandle { sender, counters },
            stop,
            worker: Some(worker),
        })
    }

    pub fn handle(&self) -> IndexHandle {
        self.handle.clone()
    }

    pub fn counters(&self) -> IndexCountersSnapshot {
        self.handle.counters()
    }

    pub fn stop(mut self) {
        self.stop_internal();
    }

    fn stop_internal(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for IndexService {
    fn drop(&mut self) {
        self.stop_internal();
    }
}

fn run_index_worker(
    mut index: SqliteIndex,
    receiver: Receiver<IndexCommand>,
    stop: Arc<AtomicBool>,
    counters: Arc<CounterInner>,
    path: &Path,
) {
    loop {
        if stop.load(Ordering::Relaxed) {
            while let Ok(command) = receiver.try_recv() {
                apply_command(&mut index, command, &counters, path);
            }
            break;
        }
        match receiver.recv_timeout(WORKER_POLL_INTERVAL) {
            Ok(command) => apply_command(&mut index, command, &counters, path),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                while let Ok(command) = receiver.try_recv() {
                    apply_command(&mut index, command, &counters, path);
                }
                break;
            }
        }
    }
    if let Err(error) = index.checkpoint() {
        counters.errors.fetch_add(1, Ordering::Relaxed);
        eprintln!(
            "pharus: index {}: cannot checkpoint database: {error:#}",
            path.display()
        );
    }
}

fn apply_command(
    index: &mut SqliteIndex,
    command: IndexCommand,
    counters: &CounterInner,
    path: &Path,
) {
    match command {
        IndexCommand::RecordFrame(input) => {
            let timestamp = match timestamp_text(input.timestamp_unix_ns) {
                Ok(timestamp) => timestamp,
                Err(error) => {
                    counters.errors.fetch_add(1, Ordering::Relaxed);
                    eprintln!(
                        "pharus: index {}: cannot record frame {}: {error:#}",
                        path.display(),
                        input.filename
                    );
                    return;
                }
            };
            let detection_count = input.detections.len() as u64;
            let frame = IndexedFrame {
                camera_id: input.camera_id,
                filename: input.filename,
                raw_filename: input.raw_filename,
                timestamp_unix_ns: input.timestamp_unix_ns,
                timestamp,
                width: input.width,
                height: input.height,
                detections: input.detections,
            };
            match index.record_frame(&frame) {
                Ok(true) => {
                    counters.frames_indexed.fetch_add(1, Ordering::Relaxed);
                    counters
                        .detections_indexed
                        .fetch_add(detection_count, Ordering::Relaxed);
                }
                Ok(false) => {}
                Err(error) => {
                    counters.errors.fetch_add(1, Ordering::Relaxed);
                    eprintln!(
                        "pharus: index {}: cannot record frame {}: {error:#}",
                        path.display(),
                        frame.filename
                    );
                }
            }
        }
        IndexCommand::RemoveFrame {
            camera_id,
            filename,
        } => match index.remove_frame(&camera_id, &filename) {
            Ok(true) => {
                counters.frames_removed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(false) => {}
            Err(error) => {
                counters.errors.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "pharus: index {}: cannot remove frame {}: {error:#}",
                    path.display(),
                    filename
                );
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::Detection;

    fn detection(label: &str, class_id: u32, score: f32) -> Detection {
        Detection {
            label: label.to_string(),
            class_id,
            score,
            box_: BoxMetadata {
                x: 1,
                y: 2,
                width: 3,
                height: 4,
            },
            normalized_box: NormalizedBox {
                xmin: 0.1,
                ymin: 0.2,
                xmax: 0.3,
                ymax: 0.4,
            },
        }
    }

    fn indexed_frame(filename: &str, timestamp_unix_ns: u64) -> IndexedFrame {
        IndexedFrame {
            camera_id: "cam0".to_string(),
            filename: filename.to_string(),
            raw_filename: Some(format!("{}_raw.jpg", filename.trim_end_matches(".jpg"))),
            timestamp_unix_ns,
            timestamp: timestamp_text(timestamp_unix_ns).unwrap(),
            width: 640,
            height: 360,
            detections: vec![detection("person", 0, 0.9)],
        }
    }

    #[test]
    fn schema_round_trips_frames_and_detections_and_is_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("nested/pharus.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        assert!(path.exists());
        let frame = indexed_frame("frame00000001.jpg", 1_700_000_000_123_456_789);
        assert!(index.record_frame(&frame).unwrap());
        assert!(!index.record_frame(&frame).unwrap());
        assert_eq!(index.frame_count().unwrap(), 1);
        assert_eq!(index.detection_count().unwrap(), 1);

        let frames = index.frames().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], frame);
        assert_eq!(frames[0].timestamp, "2023-11-14T22:13:20.123456789Z");

        drop(index);
        let reopened = SqliteIndex::open(&path).unwrap();
        assert_eq!(reopened.frames().unwrap()[0], frame);
        assert_eq!(reopened.detection_count().unwrap(), 1);
    }

    #[test]
    fn removing_a_frame_deletes_its_detections_and_accepts_raw_names() {
        let directory = tempfile::tempdir().unwrap();
        let mut index = SqliteIndex::open(&directory.path().join("index.sqlite3")).unwrap();
        let annotated = indexed_frame("frame00000001.jpg", 1_700_000_000_000_000_000);
        let raw = indexed_frame("frame00000002.jpg", 1_700_000_001_000_000_000);
        index.record_frame(&annotated).unwrap();
        index.record_frame(&raw).unwrap();
        assert!(index.remove_frame("cam0", "frame00000001.jpg").unwrap());
        assert!(index.remove_frame("cam0", "frame00000002_raw.jpg").unwrap());
        assert_eq!(index.frame_count().unwrap(), 0);
        assert_eq!(index.detection_count().unwrap(), 0);
        assert!(!index.remove_frame("cam0", "frame00000002.jpg").unwrap());
    }

    #[test]
    fn opening_a_directory_or_unsupported_schema_fails_clearly() {
        let directory = tempfile::tempdir().unwrap();
        let error = match SqliteIndex::open(directory.path()) {
            Ok(_) => panic!("opened a directory as a SQLite index"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("directory"), "{error}");

        let path = directory.path().join("future.sqlite3");
        {
            let connection = Connection::open(&path).unwrap();
            connection.pragma_update(None, "user_version", 99).unwrap();
        }
        let error = match SqliteIndex::open(&path) {
            Ok(_) => panic!("accepted an unsupported schema version"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("schema version 99"), "{error}");

        let corrupt_path = directory.path().join("corrupt.sqlite3");
        fs::write(&corrupt_path, b"not a sqlite database").unwrap();
        let error = match SqliteIndex::open(&corrupt_path) {
            Ok(_) => panic!("accepted a corrupt database"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("SQLite index"), "{error}");
        assert!(
            error.contains(&corrupt_path.display().to_string()),
            "{error}"
        );
    }

    #[test]
    fn service_consumes_typed_events_drains_on_stop_and_ignores_other_events() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("index.sqlite3");
        let service = IndexService::start(&path).unwrap();
        let handle = service.handle();
        handle.submit(&DaemonEvent::CameraState {
            camera_id: "cam0".to_string(),
            state: crate::events::CameraState::Starting,
            reason: None,
        });
        handle.submit(&DaemonEvent::FrameSaved {
            camera_id: "cam0".to_string(),
            filename: "frame00000001.jpg".to_string(),
            raw_filename: Some("frame00000001_raw.jpg".to_string()),
            timestamp_unix_ns: 1_700_000_000_000_000_000,
            width: 640,
            height: 360,
            detections: vec![detection("person", 0, 0.9)],
        });
        handle.submit(&DaemonEvent::FrameSaved {
            camera_id: "cam0".to_string(),
            filename: "frame00000002.jpg".to_string(),
            raw_filename: None,
            timestamp_unix_ns: 1_700_000_001_000_000_000,
            width: 640,
            height: 360,
            detections: Vec::new(),
        });
        handle.submit(&DaemonEvent::FramePruned {
            camera_id: "cam0".to_string(),
            filename: "frame00000001.jpg".to_string(),
        });
        service.stop();
        let counters = handle.counters();
        assert_eq!(counters.queued, 3);
        assert_eq!(counters.dropped_total, 0);
        assert_eq!(counters.frames_indexed, 2);
        assert_eq!(counters.detections_indexed, 1);
        assert_eq!(counters.frames_removed, 1);

        let index = SqliteIndex::open(&path).unwrap();
        let frames = index.frames().unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].filename, "frame00000002.jpg");
        assert_eq!(frames[0].detections.len(), 0);
    }

    fn query_frame(
        camera_id: &str,
        filename: &str,
        timestamp_unix_ns: u64,
        detections: Vec<Detection>,
    ) -> IndexedFrame {
        IndexedFrame {
            camera_id: camera_id.to_string(),
            filename: filename.to_string(),
            raw_filename: None,
            timestamp_unix_ns,
            timestamp: timestamp_text(timestamp_unix_ns).unwrap(),
            width: 640,
            height: 360,
            detections,
        }
    }

    #[test]
    fn read_only_queries_filter_order_paginate_and_return_details() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("queries.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let frames = [
            query_frame(
                "cam0",
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
                vec![detection("person", 0, 0.9), detection("car", 2, 0.8)],
            ),
            query_frame(
                "cam1",
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
                vec![detection("person", 0, 0.7)],
            ),
            query_frame(
                "cam0",
                "frame00000002.jpg",
                1_700_000_001_000_000_000,
                vec![detection("dog", 16, 0.6)],
            ),
            query_frame(
                "cam2",
                "frame00000003.jpg",
                1_700_000_002_000_000_000,
                vec![],
            ),
        ];
        for frame in &frames {
            index.record_frame(frame).unwrap();
        }
        drop(index);
        let before = fs::read(&path).unwrap();

        let reader = SqliteIndex::open_read_only(&path).unwrap();
        let page = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 2,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(page.frames.len(), 2);
        assert!(page.has_more);
        assert_eq!(page.frames[0].camera_id, "cam2");
        assert_eq!(page.frames[0].timestamp, "2023-11-14T22:13:22.000000000Z");
        assert_eq!(page.frames[1].camera_id, "cam0");
        assert_eq!(page.frames[1].filename, "frame00000002.jpg");

        let second = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 2,
                offset: 2,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(second.frames.len(), 2);
        assert!(!second.has_more);
        assert_eq!(second.frames[0].camera_id, "cam0");
        assert_eq!(second.frames[0].filename, "frame00000001.jpg");
        assert_eq!(second.frames[0].detection_count, 2);
        assert_eq!(second.frames[1].camera_id, "cam1");
        assert_eq!(second.frames[1].detection_count, 1);

        let persons = reader
            .query_frames(&FrameQuery {
                camera_id: Some("cam0".to_string()),
                label: Some("person".to_string()),
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 10,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(persons.frames.len(), 1);
        assert_eq!(persons.frames[0].filename, "frame00000001.jpg");

        let window = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: Some(1_700_000_000_000_000_001),
                to_unix_ns: Some(1_700_000_001_000_000_000),
                limit: 10,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(window.frames.len(), 1);
        assert_eq!(window.frames[0].filename, "frame00000002.jpg");

        let empty = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: Some("missing".to_string()),
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 10,
                offset: 0,
                cursor: None,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert!(empty.frames.is_empty());
        assert!(!empty.has_more);

        let first = &persons.frames[0];
        let detail = reader.frame_detail(first.id).unwrap().unwrap();
        assert_eq!(detail.id, first.id);
        assert_eq!(detail.camera_id, "cam0");
        assert_eq!(detail.filename, "frame00000001.jpg");
        assert_eq!(detail.detections.len(), 2);
        assert_eq!(detail.detections[0].label, "person");
        assert_eq!(detail.detections[1].label, "car");
        assert!(reader.frame_detail(999_999).unwrap().is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn camera_summaries_and_labels_are_ordered_empty_safe_and_read_only() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("helpers.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        for frame in [
            query_frame(
                "cam1",
                "frame00000001.jpg",
                1_000,
                vec![detection("person", 0, 0.9)],
            ),
            query_frame(
                "cam0",
                "frame00000001.jpg",
                1_000,
                vec![detection("person", 0, 0.9), detection("car", 2, 0.8)],
            ),
            query_frame(
                "cam0",
                "frame00000002.jpg",
                2_000,
                vec![detection("dog", 16, 0.6)],
            ),
        ] {
            index.record_frame(&frame).unwrap();
        }
        drop(index);
        let before = fs::read(&path).unwrap();

        let reader = SqliteIndex::open_read_only(&path).unwrap();
        let cameras = reader.camera_summaries().unwrap();
        assert_eq!(cameras.len(), 2);
        assert_eq!(cameras[0].camera_id, "cam0");
        assert_eq!(cameras[0].frame_count, 2);
        assert_eq!(cameras[0].latest_timestamp_unix_ns, 2_000);
        assert_eq!(cameras[0].latest_timestamp, timestamp_text(2_000).unwrap());
        assert_eq!(cameras[1].camera_id, "cam1");
        assert_eq!(cameras[1].frame_count, 1);
        assert_eq!(cameras[1].latest_timestamp_unix_ns, 1_000);
        assert_eq!(reader.labels().unwrap(), vec!["car", "dog", "person"]);
        assert_eq!(fs::read(&path).unwrap(), before);
        drop(reader);

        let empty_directory = tempfile::tempdir().unwrap();
        let empty_path = empty_directory.path().join("empty.sqlite3");
        drop(SqliteIndex::open(&empty_path).unwrap());
        let reader = SqliteIndex::open_read_only(&empty_path).unwrap();
        assert!(reader.camera_summaries().unwrap().is_empty());
        assert!(reader.labels().unwrap().is_empty());
    }

    #[test]
    fn read_only_open_rejects_unsupported_or_missing_databases_without_writing() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.sqlite3");
        let error = match SqliteIndex::open_read_only(&missing) {
            Ok(_) => panic!("opened a missing database read-only"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("read-only"), "{error}");
        assert!(error.contains(&missing.display().to_string()), "{error}");
        assert!(!missing.exists());

        let directory_error = match SqliteIndex::open_read_only(directory.path()) {
            Ok(_) => panic!("opened a directory read-only"),
            Err(error) => format!("{error:#}"),
        };
        assert!(directory_error.contains("directory"), "{directory_error}");

        let future = directory.path().join("future.sqlite3");
        {
            let connection = Connection::open(&future).unwrap();
            connection.pragma_update(None, "user_version", 7).unwrap();
        }
        let before = fs::read(&future).unwrap();
        let error = match SqliteIndex::open_read_only(&future) {
            Ok(_) => panic!("accepted an unsupported schema version read-only"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("schema version 7"), "{error}");
        assert_eq!(fs::read(&future).unwrap(), before);

        let path = directory.path().join("writable.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        index
            .record_frame(&indexed_frame(
                "frame00000001.jpg",
                1_700_000_000_000_000_000,
            ))
            .unwrap();
        drop(index);
        let reader = SqliteIndex::open_read_only(&path).unwrap();
        assert_eq!(reader.frame_count().unwrap(), 1);
        assert_eq!(reader.detection_count().unwrap(), 1);
        let error = reader
            .connection
            .execute("DELETE FROM frames WHERE id = 1", [])
            .unwrap_err();
        assert!(error.to_string().contains("readonly"), "{error}");
    }

    #[test]
    fn full_index_queue_drops_without_blocking_and_counts_drops() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("index.sqlite3");
        let (sender, receiver) = mpsc::sync_channel(1);
        let counters = Arc::new(CounterInner::default());
        let handle = IndexHandle { sender, counters };
        let frame = indexed_frame("frame00000001.jpg", 1);
        let command = || {
            IndexCommand::RecordFrame(FrameInput {
                camera_id: frame.camera_id.clone(),
                filename: frame.filename.clone(),
                raw_filename: frame.raw_filename.clone(),
                timestamp_unix_ns: frame.timestamp_unix_ns,
                width: frame.width,
                height: frame.height,
                detections: frame.detections.clone(),
            })
        };
        let started = std::time::Instant::now();
        assert_eq!(handle.try_send(command()), Ok(()));
        assert_eq!(handle.try_send(command()), Err(EventSendError::Full));
        assert_eq!(handle.try_send(command()), Err(EventSendError::Full));
        assert!(started.elapsed() < Duration::from_secs(1));
        let snapshot = handle.counters();
        assert_eq!(snapshot.queued, 1);
        assert_eq!(snapshot.dropped_full, 2);
        assert_eq!(snapshot.dropped_total, 2);
        drop(receiver);
        assert_eq!(
            handle.try_send(command()),
            Err(EventSendError::Disconnected)
        );
        assert_eq!(handle.counters().dropped_disconnected, 1);
        let _ = path;
    }

    fn cursor_for(frame: &FrameSummary) -> FrameCursor {
        FrameCursor {
            timestamp_unix_ns: frame.timestamp_unix_ns,
            camera_id: frame.camera_id.clone(),
            filename: frame.filename.clone(),
            sort: FrameSort::Newest,
        }
    }

    fn query_with_cursor(
        reader: &SqliteIndex,
        camera_id: Option<&str>,
        label: Option<&str>,
        from_unix_ns: Option<u64>,
        to_unix_ns: Option<u64>,
        limit: usize,
        cursor: Option<FrameCursor>,
    ) -> FramePage {
        reader
            .query_frames(&FrameQuery {
                camera_id: camera_id.map(str::to_string),
                label: label.map(str::to_string),
                from_unix_ns,
                to_unix_ns,
                limit,
                offset: 0,
                cursor,

                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap()
    }

    fn traverse_cursor_pages(
        reader: &SqliteIndex,
        camera_id: Option<&str>,
        label: Option<&str>,
        from_unix_ns: Option<u64>,
        to_unix_ns: Option<u64>,
        limit: usize,
    ) -> Vec<FrameSummary> {
        let mut frames = Vec::new();
        let mut cursor = None;
        loop {
            let page = query_with_cursor(
                reader,
                camera_id,
                label,
                from_unix_ns,
                to_unix_ns,
                limit,
                cursor.clone(),
            );
            assert!(page.frames.len() <= limit);
            frames.extend(page.frames.iter().cloned());
            if !page.has_more {
                break;
            }
            cursor = page.frames.last().map(cursor_for);
            assert!(cursor.is_some());
        }
        frames
    }

    #[test]
    fn frame_file_returns_only_path_fields_and_missing_rows() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("files.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let mut frame = query_frame(
            "cam0",
            "frame00000001.jpg",
            1_700_000_000_000_000_000,
            vec![],
        );
        frame.raw_filename = Some("frame00000001_raw.jpg".to_string());
        index.record_frame(&frame).unwrap();
        drop(index);

        let reader = SqliteIndex::open_read_only(&path).unwrap();
        let file = reader.frame_file(1).unwrap().unwrap();
        assert_eq!(file.camera_id, "cam0");
        assert_eq!(file.filename, "frame00000001.jpg");
        assert_eq!(file.raw_filename.as_deref(), Some("frame00000001_raw.jpg"));
        assert!(reader.frame_file(999).unwrap().is_none());
    }

    #[test]
    fn cursor_queries_traverse_ties_filters_and_pruned_positions() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("cursor.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let frames = [
            query_frame(
                "cam0",
                "frame00000001.jpg",
                1_000,
                vec![detection("person", 0, 0.9)],
            ),
            query_frame(
                "cam0",
                "frame00000002.jpg",
                1_000,
                vec![detection("person", 0, 0.8), detection("car", 2, 0.7)],
            ),
            query_frame(
                "cam1",
                "frame00000001.jpg",
                1_000,
                vec![detection("dog", 16, 0.6)],
            ),
            query_frame(
                "cam0",
                "frame00000003.jpg",
                2_000,
                vec![detection("person", 0, 0.95)],
            ),
            query_frame(
                "cam1",
                "frame00000002.jpg",
                2_000,
                vec![detection("car", 2, 0.75)],
            ),
            query_frame("cam2", "frame00000001.jpg", 3_000, vec![]),
        ];
        for frame in &frames {
            index.record_frame(frame).unwrap();
        }
        drop(index);

        let reader = SqliteIndex::open_read_only(&path).unwrap();
        let all = query_with_cursor(&reader, None, None, None, None, 10, None);
        assert_eq!(all.frames.len(), 6);
        assert!(!all.has_more);
        assert_eq!(all.frames[0].camera_id, "cam2");
        assert_eq!(all.frames[1].camera_id, "cam0");
        assert_eq!(all.frames[1].filename, "frame00000003.jpg");
        assert_eq!(all.frames[2].camera_id, "cam1");
        assert_eq!(all.frames[3].camera_id, "cam0");
        assert_eq!(all.frames[3].filename, "frame00000001.jpg");
        assert_eq!(all.frames[4].camera_id, "cam0");
        assert_eq!(all.frames[4].filename, "frame00000002.jpg");
        assert_eq!(all.frames[5].camera_id, "cam1");

        let paged = traverse_cursor_pages(&reader, None, None, None, None, 2);
        assert_eq!(
            paged.iter().map(|frame| frame.id).collect::<Vec<_>>(),
            all.frames.iter().map(|frame| frame.id).collect::<Vec<_>>()
        );

        let cam0 = traverse_cursor_pages(&reader, Some("cam0"), None, None, None, 1);
        assert_eq!(cam0.len(), 3);
        assert!(cam0.iter().all(|frame| frame.camera_id == "cam0"));
        assert_eq!(cam0[0].filename, "frame00000003.jpg");
        assert_eq!(cam0[1].filename, "frame00000001.jpg");
        assert_eq!(cam0[2].filename, "frame00000002.jpg");

        let persons = traverse_cursor_pages(&reader, None, Some("person"), None, None, 1);
        assert_eq!(persons.len(), 3);
        assert!(persons
            .iter()
            .all(|frame| frame.filename != "frame00000002.jpg"
                || frame.camera_id == "cam0"
                || frame.camera_id == "cam1"));
        assert_eq!(persons[0].filename, "frame00000003.jpg");
        assert_eq!(persons[1].camera_id, "cam0");
        assert_eq!(persons[1].filename, "frame00000001.jpg");
        assert_eq!(persons[2].filename, "frame00000002.jpg");

        let window = traverse_cursor_pages(&reader, None, None, Some(1_000), Some(2_000), 2);
        assert_eq!(window.len(), 5);
        assert_eq!(
            window.iter().map(|frame| frame.id).collect::<Vec<_>>(),
            all.frames[1..]
                .iter()
                .map(|frame| frame.id)
                .collect::<Vec<_>>()
        );

        let first_cursor = cursor_for(&all.frames[0]);
        let next = query_with_cursor(&reader, None, None, None, None, 2, Some(first_cursor));
        assert_eq!(next.frames.len(), 2);
        assert_eq!(next.frames[0].id, all.frames[1].id);
        assert_eq!(next.frames[1].id, all.frames[2].id);

        let mut writable = SqliteIndex::open(&path).unwrap();
        assert!(writable.remove_frame("cam2", "frame00000001.jpg").unwrap());
        assert!(writable.remove_frame("cam0", "frame00000003.jpg").unwrap());
        drop(writable);
        let after_prune = query_with_cursor(
            &reader,
            None,
            None,
            None,
            None,
            2,
            Some(cursor_for(&all.frames[1])),
        );
        assert_eq!(after_prune.frames.len(), 2);
        assert_eq!(after_prune.frames[0].id, all.frames[2].id);
        assert_eq!(after_prune.frames[1].id, all.frames[3].id);
        let pruned_first_cursor = query_with_cursor(
            &reader,
            None,
            None,
            None,
            None,
            2,
            Some(cursor_for(&all.frames[0])),
        );
        assert_eq!(pruned_first_cursor.frames[0].id, all.frames[2].id);

        let conflict = reader.query_frames(&FrameQuery {
            camera_id: None,
            label: None,
            from_unix_ns: None,
            to_unix_ns: None,
            limit: 2,
            offset: 1,
            cursor: Some(cursor_for(&all.frames[0])),

            sort: FrameSort::Newest,
            include_total: false,
        });
        assert!(conflict.is_err());
    }
    #[test]
    fn frame_queries_support_sorting_totals_and_filtered_context() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("context.sqlite3");
        let mut index = SqliteIndex::open(&path).unwrap();
        let frames = [
            query_frame(
                "cam0",
                "frame00000001.jpg",
                1_000,
                vec![detection("person", 0, 0.9)],
            ),
            query_frame(
                "cam0",
                "frame00000002.jpg",
                1_000,
                vec![detection("car", 2, 0.8)],
            ),
            query_frame(
                "cam1",
                "frame00000001.jpg",
                2_000,
                vec![detection("person", 0, 0.7)],
            ),
            query_frame("cam2", "frame00000001.jpg", 3_000, vec![]),
        ];
        for frame in &frames {
            index.record_frame(frame).unwrap();
        }
        drop(index);
        let reader = SqliteIndex::open_read_only(&path).unwrap();

        let default_newest = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 10,
                offset: 0,
                cursor: None,
                sort: FrameSort::Newest,
                include_total: true,
            })
            .unwrap();
        assert_eq!(default_newest.total, Some(4));
        let newest_names: Vec<_> = default_newest
            .frames
            .iter()
            .map(|frame| (frame.camera_id.as_str(), frame.filename.as_str()))
            .collect();
        assert_eq!(
            newest_names,
            vec![
                ("cam2", "frame00000001.jpg"),
                ("cam1", "frame00000001.jpg"),
                ("cam0", "frame00000001.jpg"),
                ("cam0", "frame00000002.jpg"),
            ]
        );

        let filtered = reader
            .query_frames(&FrameQuery {
                camera_id: Some("cam0".to_string()),
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 1,
                offset: 0,
                cursor: None,
                sort: FrameSort::Oldest,
                include_total: true,
            })
            .unwrap();
        assert_eq!(filtered.total, Some(2));
        assert!(filtered.has_more);
        assert_eq!(filtered.frames[0].filename, "frame00000001.jpg");

        let no_total = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: Some("missing".to_string()),
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 10,
                offset: 0,
                cursor: None,
                sort: FrameSort::Newest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(no_total.total, None);
        assert!(no_total.frames.is_empty());

        let all_oldest = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 10,
                offset: 0,
                cursor: None,
                sort: FrameSort::Oldest,
                include_total: false,
            })
            .unwrap();
        let asc_names: Vec<_> = all_oldest
            .frames
            .iter()
            .map(|frame| (frame.camera_id.as_str(), frame.filename.as_str()))
            .collect();
        assert_eq!(
            asc_names,
            vec![
                ("cam0", "frame00000001.jpg"),
                ("cam0", "frame00000002.jpg"),
                ("cam1", "frame00000001.jpg"),
                ("cam2", "frame00000001.jpg"),
            ]
        );

        let next_page = reader
            .query_frames(&FrameQuery {
                camera_id: None,
                label: None,
                from_unix_ns: None,
                to_unix_ns: None,
                limit: 2,
                offset: 0,
                cursor: Some(FrameCursor {
                    timestamp_unix_ns: all_oldest.frames[0].timestamp_unix_ns,
                    camera_id: all_oldest.frames[0].camera_id.clone(),
                    filename: all_oldest.frames[0].filename.clone(),
                    sort: FrameSort::Oldest,
                }),
                sort: FrameSort::Oldest,
                include_total: false,
            })
            .unwrap();
        assert_eq!(next_page.frames.len(), 2);
        assert_eq!(next_page.frames[0].camera_id, "cam0");
        assert_eq!(next_page.frames[0].filename, "frame00000002.jpg");
        assert_eq!(next_page.frames[1].camera_id, "cam1");

        let mismatch = reader.query_frames(&FrameQuery {
            camera_id: None,
            label: None,
            from_unix_ns: None,
            to_unix_ns: None,
            limit: 2,
            offset: 0,
            cursor: Some(FrameCursor {
                timestamp_unix_ns: all_oldest.frames[0].timestamp_unix_ns,
                camera_id: all_oldest.frames[0].camera_id.clone(),
                filename: all_oldest.frames[0].filename.clone(),
                sort: FrameSort::Oldest,
            }),
            sort: FrameSort::Newest,
            include_total: false,
        });
        assert!(mismatch.is_err());

        let target_id = default_newest.frames[2].id;
        let context = reader
            .frame_context(
                target_id,
                &FrameContextQuery {
                    camera_id: None,
                    label: None,
                    from_unix_ns: None,
                    to_unix_ns: None,
                    sort: FrameSort::Newest,
                },
            )
            .unwrap()
            .unwrap();
        assert!(context.in_result);
        assert_eq!(context.position, Some(3));
        assert_eq!(context.total, 4);
        assert_eq!(context.previous.as_ref().unwrap().camera_id, "cam1");
        assert_eq!(context.next.as_ref().unwrap().filename, "frame00000002.jpg");

        let camera_context = reader
            .frame_context(
                target_id,
                &FrameContextQuery {
                    camera_id: Some("cam0".to_string()),
                    label: None,
                    from_unix_ns: None,
                    to_unix_ns: None,
                    sort: FrameSort::Oldest,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(camera_context.position, Some(1));
        assert_eq!(camera_context.total, 2);
        assert!(camera_context.previous.is_none());
        assert_eq!(
            camera_context.next.as_ref().unwrap().filename,
            "frame00000002.jpg"
        );

        let excluded = reader
            .frame_context(
                target_id,
                &FrameContextQuery {
                    camera_id: None,
                    label: Some("car".to_string()),
                    from_unix_ns: None,
                    to_unix_ns: None,
                    sort: FrameSort::Newest,
                },
            )
            .unwrap()
            .unwrap();
        assert!(!excluded.in_result);
        assert_eq!(excluded.position, None);
        assert_eq!(excluded.total, 1);
        assert!(excluded.previous.is_none());
        assert!(excluded.next.is_none());
        assert!(reader
            .frame_context(
                999_999,
                &FrameContextQuery {
                    camera_id: None,
                    label: None,
                    from_unix_ns: None,
                    to_unix_ns: None,
                    sort: FrameSort::Newest,
                },
            )
            .unwrap()
            .is_none());
    }
}
