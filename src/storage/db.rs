use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use roaring::RoaringBitmap;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub const FLAG_THUMB: i64 = 1 << 0;
pub const FLAG_EXIF: i64 = 1 << 1;
pub const FLAG_GEO: i64 = 1 << 2;
pub const FLAG_VISUAL: i64 = 1 << 3;
pub const FLAG_CLIP: i64 = 1 << 4;
pub const FLAG_OCR: i64 = 1 << 5;
pub const FLAG_FACE: i64 = 1 << 6;
pub const FLAG_FULLTEXT: i64 = 1 << 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhotoRecord {
    pub id: i64,
    pub blake3: String,
    pub filename: String,
    pub orig_path: String,
    pub file_size: i64,
    pub mime_type: String,
    pub media_type: String,
    pub width: i32,
    pub height: i32,
    pub aspect_ratio: f64,
    pub thumbhash: Option<String>,
    pub thumb_pack_id: Option<u32>,
    pub thumb_offset: Option<u64>,
    pub thumb_len: Option<u32>,
    pub preview_pack_id: Option<u32>,
    pub preview_offset: Option<u64>,
    pub preview_len: Option<u32>,
    pub taken_at: i64,
    pub taken_month: String,
    pub created_at: i64,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<String>,
    pub iso: Option<i32>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
    pub country: Option<String>,
    pub admin1: Option<String>,
    pub city: Option<String>,
    pub location_name: Option<String>,
    pub ocr_text: Option<String>,
    pub dominant_color: Option<String>,
    pub duration_ms: Option<i64>,
    pub live_video_path: Option<String>,
    pub is_favorite: bool,
    pub is_deleted: bool,
    pub deleted_at: Option<i64>,
    pub index_flags: i64,
}

/// Ultra-compact photo item sent to the Web timeline (keeps payloads tiny even for 1M photos).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineItem {
    pub id: i64,
    pub w: i32,
    pub h: i32,
    pub th: Option<String>,
    pub ts: i64,
    pub mt: String,
    pub fav: bool,
    pub dur: Option<i64>,
    pub col: Option<String>,
    pub loc: Option<String>,
    pub has_thumb: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeBucket {
    pub month: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewPhotoInput {
    pub blake3: String,
    pub filename: String,
    pub orig_path: String,
    pub file_size: i64,
    pub mime_type: String,
    pub media_type: String,
    pub width: i32,
    pub height: i32,
    pub thumbhash: Option<String>,
    pub thumb_pack_id: Option<u32>,
    pub thumb_offset: Option<u64>,
    pub thumb_len: Option<u32>,
    pub preview_pack_id: Option<u32>,
    pub preview_offset: Option<u64>,
    pub preview_len: Option<u32>,
    pub taken_at: i64,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub lens_model: Option<String>,
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    pub shutter_speed: Option<String>,
    pub iso: Option<i32>,
    pub gps_lat: Option<f64>,
    pub gps_lon: Option<f64>,
    pub country: Option<String>,
    pub admin1: Option<String>,
    pub city: Option<String>,
    pub location_name: Option<String>,
    pub dominant_color: Option<String>,
    pub duration_ms: Option<i64>,
    pub index_flags: i64,
    pub quick_hash: Option<String>,
    pub cloud_asset_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlbumRecord {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub cover_photo_id: Option<i64>,
    pub is_smart: bool,
    pub smart_query: Option<String>,
    pub photo_count: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonRecord {
    pub id: i64,
    pub name: Option<String>,
    pub cover_face_id: Option<i64>,
    pub face_count: i64,
    pub photo_count: i64,
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaceRecord {
    pub id: i64,
    pub photo_id: i64,
    pub person_id: Option<i64>,
    pub person_name: Option<String>,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub score: f64,
    pub thumb_pack_id: Option<u32>,
    pub thumb_offset: Option<u64>,
    pub thumb_len: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoFrameRecord {
    pub id: i64,
    pub photo_id: i64,
    pub timestamp_ms: i64,
    pub ocr_text: Option<String>,
    pub thumb_pack_id: Option<u32>,
    pub thumb_offset: Option<u64>,
    pub thumb_len: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: i64,
    pub photo_id: i64,
    pub stage: String,
    pub priority: i32,
    pub status: String,
    pub attempts: i32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadSessionRecord {
    pub id: String,
    pub filename: String,
    pub blake3: Option<String>,
    pub total_size: i64,
    pub received_bytes: i64,
    pub album_id: Option<i64>,
    pub last_modified_ms: Option<i64>,
    pub cloud_asset_id: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct SyncPhotoCandidate {
    pub id: i64,
    pub filename: String,
    pub file_size: i64,
    pub taken_at: i64,
    pub width: i32,
    pub height: i32,
    pub duration_ms: Option<i64>,
    pub media_type: String,
    pub quick_hash: Option<String>,
    pub cloud_asset_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupTargetRecord {
    pub id: i64,
    pub name: String,
    /// "local" | "ftp"
    pub kind: String,
    /// Local/SMB directory path or FTP remote base path
    pub remote_path: String,
    pub ftp_host: Option<String>,
    pub ftp_port: i32,
    pub ftp_user: Option<String>,
    #[serde(skip_serializing)]
    pub ftp_pass: Option<String>,
    pub has_password: bool,
    pub include_indexes: bool,
    pub schedule_enabled: bool,
    pub schedule_interval_hours: i64,
    /// Preferred local hour (0..23) for daily/weekly schedules; -1 = pure interval
    pub schedule_hour: i32,
    /// Keep latest N snapshots (0 = keep all)
    pub retention_count: i32,
    pub last_backup_at: Option<i64>,
    pub last_status: Option<String>,
    pub last_snapshot_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupTargetInput {
    pub name: String,
    pub kind: String,
    pub remote_path: String,
    pub ftp_host: Option<String>,
    pub ftp_port: Option<i32>,
    pub ftp_user: Option<String>,
    pub ftp_pass: Option<String>,
    pub include_indexes: bool,
    pub schedule_enabled: bool,
    pub schedule_interval_hours: i64,
    pub schedule_hour: i32,
    pub retention_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupRunRecord {
    pub id: i64,
    pub target_id: i64,
    pub target_name: String,
    /// "backup" | "restore" | "prune"
    pub kind: String,
    pub snapshot_id: Option<String>,
    /// "success" | "failed" | "cancelled"
    pub status: String,
    pub include_indexes: bool,
    pub total_files: i64,
    pub transferred_files: i64,
    pub transferred_bytes: i64,
    pub skipped_files: i64,
    pub message: Option<String>,
    pub started_at: i64,
    pub finished_at: i64,
}

#[derive(Debug, Clone)]
pub struct BackupPhotoRow {
    #[allow(dead_code)]
    pub id: i64,
    pub blake3: String,
    pub orig_path: String,
    pub filename: String,
    pub file_size: i64,
    pub media_type: String,
    pub taken_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LibraryStats {
    pub total_photos: i64,
    pub total_videos: i64,
    pub total_raws: i64,
    pub total_favorites: i64,
    pub total_trash: i64,
    pub total_bytes: i64,
    pub total_albums: i64,
    pub total_people: i64,
    pub total_faces: i64,
    pub total_tags: i64,
    pub indexed_clip: i64,
    pub indexed_ocr: i64,
    pub indexed_face: i64,
    pub indexed_visual: i64,
    pub pending_jobs: i64,
    pub failed_jobs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapCluster {
    pub lat: f64,
    pub lon: f64,
    pub count: i64,
    pub sample_photo_id: i64,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct FilterCriteria {
    pub date_from_ms: Option<i64>,
    pub date_to_ms: Option<i64>,
    pub media_type: Option<String>,
    pub favorite_only: bool,
    pub orientation: Option<String>, // "landscape" | "portrait" | "square"
    pub camera_like: Option<String>,
    pub lens_like: Option<String>,
    pub location_like: Option<String>,
    pub album_id: Option<i64>,
    pub person_ids: Vec<i64>,
    pub exclude_person_ids: Vec<i64>,
    pub tag_names: Vec<String>,
    pub exclude_tags: Vec<String>,
    pub bbox: Option<(f64, f64, f64, f64)>, // (min_lat, min_lon, max_lat, max_lon)
    pub min_width: Option<i32>,
    pub include_deleted: bool,
}

impl FilterCriteria {
    pub fn has_any_filter(&self) -> bool {
        self.date_from_ms.is_some()
            || self.date_to_ms.is_some()
            || self.media_type.is_some()
            || self.favorite_only
            || self.orientation.is_some()
            || self.camera_like.is_some()
            || self.lens_like.is_some()
            || self.location_like.is_some()
            || self.album_id.is_some()
            || !self.person_ids.is_empty()
            || !self.exclude_person_ids.is_empty()
            || !self.tag_names.is_empty()
            || !self.exclude_tags.is_empty()
            || self.bbox.is_some()
            || self.min_width.is_some()
    }
}

pub struct Database {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    rr: AtomicUsize,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let writer = Self::open_conn(path, false)?;
        Self::init_schema(&writer)?;

        let reader_count = num_cpus::get().clamp(2, 8);
        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            readers.push(Mutex::new(Self::open_conn(path, true)?));
        }

        Ok(Self {
            writer: Mutex::new(writer),
            readers,
            rr: AtomicUsize::new(0),
        })
    }

    fn open_conn(path: &Path, read_only: bool) -> Result<Connection> {
        let flags = if read_only {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
        } else {
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX
        };
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("Failed to open SQLite DB at {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(15))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA temp_store = MEMORY;
             PRAGMA mmap_size = 536870912;
             PRAGMA cache_size = -65536;
             PRAGMA foreign_keys = ON;",
        )?;
        Ok(conn)
    }

    fn read_conn(&self) -> parking_lot::MutexGuard<'_, Connection> {
        let idx = self.rr.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[idx].lock()
    }

    fn init_schema(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS photos (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                blake3 TEXT NOT NULL UNIQUE,
                filename TEXT NOT NULL,
                orig_path TEXT NOT NULL,
                file_size INTEGER NOT NULL,
                mime_type TEXT NOT NULL,
                media_type TEXT NOT NULL DEFAULT 'photo',
                width INTEGER NOT NULL DEFAULT 0,
                height INTEGER NOT NULL DEFAULT 0,
                aspect_ratio REAL NOT NULL DEFAULT 1.0,
                thumbhash TEXT,
                thumb_pack_id INTEGER,
                thumb_offset INTEGER,
                thumb_len INTEGER,
                preview_pack_id INTEGER,
                preview_offset INTEGER,
                preview_len INTEGER,
                taken_at INTEGER NOT NULL,
                taken_month TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                camera_make TEXT,
                camera_model TEXT,
                lens_model TEXT,
                focal_length REAL,
                aperture REAL,
                shutter_speed TEXT,
                iso INTEGER,
                gps_lat REAL,
                gps_lon REAL,
                country TEXT,
                admin1 TEXT,
                city TEXT,
                location_name TEXT,
                ocr_text TEXT,
                dominant_color TEXT,
                duration_ms INTEGER,
                live_video_path TEXT,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                is_deleted INTEGER NOT NULL DEFAULT 0,
                deleted_at INTEGER,
                index_flags INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_photos_timeline
                ON photos (is_deleted, taken_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_photos_month
                ON photos (is_deleted, taken_month DESC, taken_at DESC, id DESC);
            CREATE INDEX IF NOT EXISTS idx_photos_fav
                ON photos (is_deleted, is_favorite, taken_at DESC);
            CREATE INDEX IF NOT EXISTS idx_photos_media
                ON photos (is_deleted, media_type, taken_at DESC);
            CREATE INDEX IF NOT EXISTS idx_photos_gps
                ON photos (is_deleted, gps_lat, gps_lon) WHERE gps_lat IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_photos_camera
                ON photos (is_deleted, camera_model);

            CREATE TABLE IF NOT EXISTS albums (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                description TEXT,
                cover_photo_id INTEGER,
                is_smart INTEGER NOT NULL DEFAULT 0,
                smart_query TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS album_photos (
                album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
                photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
                added_at INTEGER NOT NULL,
                PRIMARY KEY (album_id, photo_id)
            );
            CREATE INDEX IF NOT EXISTS idx_album_photos_photo ON album_photos (photo_id);

            CREATE TABLE IF NOT EXISTS tags (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE COLLATE NOCASE
            );

            CREATE TABLE IF NOT EXISTS photo_tags (
                photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
                tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
                PRIMARY KEY (photo_id, tag_id)
            );
            CREATE INDEX IF NOT EXISTS idx_photo_tags_tag ON photo_tags (tag_id);

            CREATE TABLE IF NOT EXISTS people (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT,
                cover_face_id INTEGER,
                hidden INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS faces (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
                person_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
                x REAL NOT NULL,
                y REAL NOT NULL,
                w REAL NOT NULL,
                h REAL NOT NULL,
                score REAL NOT NULL DEFAULT 0.0,
                thumb_pack_id INTEGER,
                thumb_offset INTEGER,
                thumb_len INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_faces_photo ON faces (photo_id);
            CREATE INDEX IF NOT EXISTS idx_faces_person ON faces (person_id, photo_id);

            CREATE TABLE IF NOT EXISTS video_frames (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
                timestamp_ms INTEGER NOT NULL,
                ocr_text TEXT,
                thumb_pack_id INTEGER,
                thumb_offset INTEGER,
                thumb_len INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_video_frames_photo ON video_frames (photo_id, timestamp_ms);

            CREATE TABLE IF NOT EXISTS jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                photo_id INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
                stage TEXT NOT NULL,
                priority INTEGER NOT NULL DEFAULT 50,
                status TEXT NOT NULL DEFAULT 'pending',
                attempts INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE (photo_id, stage)
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_dequeue
                ON jobs (status, priority DESC, id ASC);

            CREATE TABLE IF NOT EXISTS upload_sessions (
                id TEXT PRIMARY KEY,
                filename TEXT NOT NULL,
                blake3 TEXT,
                total_size INTEGER NOT NULL,
                received_bytes INTEGER NOT NULL DEFAULT 0,
                album_id INTEGER,
                last_modified_ms INTEGER,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS search_history (
                query TEXT PRIMARY KEY,
                used_at INTEGER NOT NULL,
                hits INTEGER NOT NULL DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS kv_settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS backup_targets (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                kind TEXT NOT NULL,
                remote_path TEXT NOT NULL,
                ftp_host TEXT,
                ftp_port INTEGER NOT NULL DEFAULT 21,
                ftp_user TEXT,
                ftp_pass TEXT,
                include_indexes INTEGER NOT NULL DEFAULT 0,
                schedule_enabled INTEGER NOT NULL DEFAULT 0,
                schedule_interval_hours INTEGER NOT NULL DEFAULT 24,
                schedule_hour INTEGER NOT NULL DEFAULT 3,
                retention_count INTEGER NOT NULL DEFAULT 0,
                last_backup_at INTEGER,
                last_status TEXT,
                last_snapshot_id TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS backup_synced_objects (
                target_id INTEGER NOT NULL REFERENCES backup_targets(id) ON DELETE CASCADE,
                blake3 TEXT NOT NULL,
                remote_rel_path TEXT NOT NULL,
                file_size INTEGER NOT NULL,
                synced_at INTEGER NOT NULL,
                PRIMARY KEY (target_id, blake3)
            );

            CREATE TABLE IF NOT EXISTS backup_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                target_id INTEGER NOT NULL REFERENCES backup_targets(id) ON DELETE CASCADE,
                target_name TEXT NOT NULL,
                kind TEXT NOT NULL,
                snapshot_id TEXT,
                status TEXT NOT NULL,
                include_indexes INTEGER NOT NULL DEFAULT 0,
                total_files INTEGER NOT NULL DEFAULT 0,
                transferred_files INTEGER NOT NULL DEFAULT 0,
                transferred_bytes INTEGER NOT NULL DEFAULT 0,
                skipped_files INTEGER NOT NULL DEFAULT 0,
                message TEXT,
                started_at INTEGER NOT NULL,
                finished_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_backup_runs_time ON backup_runs (started_at DESC);
            "#,
        )?;

        // Idempotent schema migrations for existing libraries (zero-downtime upgrade!)
        Self::ensure_column(conn, "photos", "quick_hash", "TEXT")?;
        Self::ensure_column(conn, "photos", "cloud_asset_id", "TEXT")?;
        Self::ensure_column(conn, "upload_sessions", "cloud_asset_id", "TEXT")?;
        conn.execute_batch(
            r#"
            CREATE INDEX IF NOT EXISTS idx_photos_quick_hash ON photos (quick_hash) WHERE quick_hash IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_photos_cloud_id ON photos (cloud_asset_id) WHERE cloud_asset_id IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_photos_sync_meta ON photos (is_deleted, file_size, taken_at);
            "#,
        )?;
        Ok(())
    }

    fn ensure_column(conn: &Connection, table: &str, col: &str, col_def: &str) -> Result<()> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let exists = stmt
            .query_map([], |r| r.get::<_, String>(1))?
            .flatten()
            .any(|name| name.eq_ignore_ascii_case(col));
        if !exists {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {col} {col_def}"),
                [],
            )?;
        }
        Ok(())
    }

    pub fn month_key(taken_at_ms: i64) -> String {
        DateTime::<Utc>::from_timestamp_millis(taken_at_ms)
            .unwrap_or_else(Utc::now)
            .format("%Y-%m")
            .to_string()
    }

    pub fn find_existing_hashes(&self, hashes: &[String]) -> Result<Vec<(String, i64)>> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.read_conn();
        let mut found = Vec::new();
        for chunk in hashes.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!("SELECT blake3, id FROM photos WHERE blake3 IN ({placeholders})");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                found.push(row?);
            }
        }
        Ok(found)
    }

    pub fn find_photo_id_by_blake3(&self, blake3: &str) -> Result<Option<i64>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id FROM photos WHERE blake3 = ?1",
                params![blake3],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn insert_photo(&self, input: &NewPhotoInput) -> Result<i64> {
        let now = Utc::now().timestamp_millis();
        let month = Self::month_key(input.taken_at);
        let aspect = if input.height > 0 {
            (input.width as f64 / input.height as f64).clamp(0.2, 5.0)
        } else {
            1.0
        };
        let conn = self.writer.lock();
        conn.execute(
            r#"INSERT INTO photos (
                blake3, filename, orig_path, file_size, mime_type, media_type,
                width, height, aspect_ratio, thumbhash,
                thumb_pack_id, thumb_offset, thumb_len,
                preview_pack_id, preview_offset, preview_len,
                taken_at, taken_month, created_at,
                camera_make, camera_model, lens_model, focal_length, aperture, shutter_speed, iso,
                gps_lat, gps_lon, country, admin1, city, location_name,
                dominant_color, duration_ms, index_flags,
                quick_hash, cloud_asset_id
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13,
                ?14, ?15, ?16,
                ?17, ?18, ?19,
                ?20, ?21, ?22, ?23, ?24, ?25, ?26,
                ?27, ?28, ?29, ?30, ?31, ?32,
                ?33, ?34, ?35,
                ?36, ?37
            )"#,
            params![
                input.blake3,
                input.filename,
                input.orig_path,
                input.file_size,
                input.mime_type,
                input.media_type,
                input.width,
                input.height,
                aspect,
                input.thumbhash,
                input.thumb_pack_id.map(|v| v as i64),
                input.thumb_offset.map(|v| v as i64),
                input.thumb_len.map(|v| v as i64),
                input.preview_pack_id.map(|v| v as i64),
                input.preview_offset.map(|v| v as i64),
                input.preview_len.map(|v| v as i64),
                input.taken_at,
                month,
                now,
                input.camera_make,
                input.camera_model,
                input.lens_model,
                input.focal_length,
                input.aperture,
                input.shutter_speed,
                input.iso,
                input.gps_lat,
                input.gps_lon,
                input.country,
                input.admin1,
                input.city,
                input.location_name,
                input.dominant_color,
                input.duration_ms,
                input.index_flags,
                input.quick_hash,
                input.cloud_asset_id
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_photo(&self, id: i64) -> Result<Option<PhotoRecord>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id, blake3, filename, orig_path, file_size, mime_type, media_type,
                        width, height, aspect_ratio, thumbhash,
                        thumb_pack_id, thumb_offset, thumb_len,
                        preview_pack_id, preview_offset, preview_len,
                        taken_at, taken_month, created_at,
                        camera_make, camera_model, lens_model, focal_length, aperture, shutter_speed, iso,
                        gps_lat, gps_lon, country, admin1, city, location_name,
                        ocr_text, dominant_color, duration_ms, live_video_path,
                        is_favorite, is_deleted, deleted_at, index_flags
                 FROM photos WHERE id = ?1",
                params![id],
                Self::row_to_photo,
            )
            .optional()?)
    }

    fn row_to_photo(r: &rusqlite::Row<'_>) -> rusqlite::Result<PhotoRecord> {
        Ok(PhotoRecord {
            id: r.get(0)?,
            blake3: r.get(1)?,
            filename: r.get(2)?,
            orig_path: r.get(3)?,
            file_size: r.get(4)?,
            mime_type: r.get(5)?,
            media_type: r.get(6)?,
            width: r.get(7)?,
            height: r.get(8)?,
            aspect_ratio: r.get(9)?,
            thumbhash: r.get(10)?,
            thumb_pack_id: r.get::<_, Option<i64>>(11)?.map(|v| v as u32),
            thumb_offset: r.get::<_, Option<i64>>(12)?.map(|v| v as u64),
            thumb_len: r.get::<_, Option<i64>>(13)?.map(|v| v as u32),
            preview_pack_id: r.get::<_, Option<i64>>(14)?.map(|v| v as u32),
            preview_offset: r.get::<_, Option<i64>>(15)?.map(|v| v as u64),
            preview_len: r.get::<_, Option<i64>>(16)?.map(|v| v as u32),
            taken_at: r.get(17)?,
            taken_month: r.get(18)?,
            created_at: r.get(19)?,
            camera_make: r.get(20)?,
            camera_model: r.get(21)?,
            lens_model: r.get(22)?,
            focal_length: r.get(23)?,
            aperture: r.get(24)?,
            shutter_speed: r.get(25)?,
            iso: r.get(26)?,
            gps_lat: r.get(27)?,
            gps_lon: r.get(28)?,
            country: r.get(29)?,
            admin1: r.get(30)?,
            city: r.get(31)?,
            location_name: r.get(32)?,
            ocr_text: r.get(33)?,
            dominant_color: r.get(34)?,
            duration_ms: r.get(35)?,
            live_video_path: r.get(36)?,
            is_favorite: r.get::<_, i64>(37)? != 0,
            is_deleted: r.get::<_, i64>(38)? != 0,
            deleted_at: r.get(39)?,
            index_flags: r.get(40)?,
        })
    }

    pub fn get_photos_by_ids(&self, ids: &[i64]) -> Result<Vec<TimelineItem>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.read_conn();
        let mut map = std::collections::HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(400) {
            let ph = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id, width, height, thumbhash, taken_at, media_type, is_favorite, duration_ms, dominant_color, location_name, thumb_pack_id
                 FROM photos WHERE id IN ({ph}) AND is_deleted = 0"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                Ok(TimelineItem {
                    id: r.get(0)?,
                    w: r.get(1)?,
                    h: r.get(2)?,
                    th: r.get(3)?,
                    ts: r.get(4)?,
                    mt: r.get(5)?,
                    fav: r.get::<_, i64>(6)? != 0,
                    dur: r.get(7)?,
                    col: r.get(8)?,
                    loc: r.get(9)?,
                    has_thumb: r.get::<_, Option<i64>>(10)?.is_some(),
                })
            })?;
            for row in rows {
                let item = row?;
                map.insert(item.id, item);
            }
        }
        Ok(ids.iter().filter_map(|id| map.remove(id)).collect())
    }

    /// Time buckets for instant 1M-photo timeline scrubber rendering (tiny payload).
    pub fn get_time_buckets(
        &self,
        favorite_only: bool,
        media_type: Option<&str>,
        trash_only: bool,
        album_id: Option<i64>,
        person_id: Option<i64>,
    ) -> Result<Vec<TimeBucket>> {
        let conn = self.read_conn();
        let deleted_val = if trash_only { 1 } else { 0 };
        let mut joins = String::new();
        let mut wheres = vec![format!("p.is_deleted = {deleted_val}")];
        let mut param_vals: Vec<rusqlite::types::Value> = Vec::new();

        if favorite_only {
            wheres.push("p.is_favorite = 1".to_string());
        }
        if let Some(mt) = media_type {
            param_vals.push(mt.to_string().into());
            wheres.push(format!("p.media_type = ?{}", param_vals.len()));
        }
        if let Some(aid) = album_id {
            joins.push_str(" JOIN album_photos ap ON ap.photo_id = p.id");
            param_vals.push(aid.into());
            wheres.push(format!("ap.album_id = ?{}", param_vals.len()));
        }
        if let Some(pid) = person_id {
            joins.push_str(" JOIN (SELECT DISTINCT photo_id FROM faces WHERE person_id = ?100) f ON f.photo_id = p.id");
            // Replace placeholder cleanly
            param_vals.push(pid.into());
            let idx = param_vals.len();
            joins = joins.replace("?100", &format!("?{idx}"));
        }

        let sql = format!(
            "SELECT p.taken_month, COUNT(*) FROM photos p {joins} WHERE {} GROUP BY p.taken_month ORDER BY p.taken_month DESC",
            wheres.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(param_vals.iter()), |r| {
            Ok(TimeBucket {
                month: r.get(0)?,
                count: r.get(1)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_bucket_items(
        &self,
        month: &str,
        favorite_only: bool,
        media_type: Option<&str>,
        trash_only: bool,
        album_id: Option<i64>,
        person_id: Option<i64>,
    ) -> Result<Vec<TimelineItem>> {
        let conn = self.read_conn();
        let deleted_val = if trash_only { 1 } else { 0 };
        let mut joins = String::new();
        let mut param_vals: Vec<rusqlite::types::Value> = vec![month.to_string().into()];
        let mut wheres = vec![
            format!("p.is_deleted = {deleted_val}"),
            "p.taken_month = ?1".to_string(),
        ];

        if favorite_only {
            wheres.push("p.is_favorite = 1".to_string());
        }
        if let Some(mt) = media_type {
            param_vals.push(mt.to_string().into());
            wheres.push(format!("p.media_type = ?{}", param_vals.len()));
        }
        if let Some(aid) = album_id {
            joins.push_str(" JOIN album_photos ap ON ap.photo_id = p.id");
            param_vals.push(aid.into());
            wheres.push(format!("ap.album_id = ?{}", param_vals.len()));
        }
        if let Some(pid) = person_id {
            param_vals.push(pid.into());
            let idx = param_vals.len();
            joins.push_str(&format!(
                " JOIN (SELECT DISTINCT photo_id FROM faces WHERE person_id = ?{idx}) f ON f.photo_id = p.id"
            ));
        }

        let sql = format!(
            "SELECT p.id, p.width, p.height, p.thumbhash, p.taken_at, p.media_type, p.is_favorite, p.duration_ms, p.dominant_color, p.location_name, p.thumb_pack_id
             FROM photos p {joins}
             WHERE {}
             ORDER BY p.taken_at DESC, p.id DESC",
            wheres.join(" AND ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(param_vals.iter()), |r| {
            Ok(TimelineItem {
                id: r.get(0)?,
                w: r.get(1)?,
                h: r.get(2)?,
                th: r.get(3)?,
                ts: r.get(4)?,
                mt: r.get(5)?,
                fav: r.get::<_, i64>(6)? != 0,
                dur: r.get(7)?,
                col: r.get(8)?,
                loc: r.get(9)?,
                has_thumb: r.get::<_, Option<i64>>(10)?.is_some(),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Build a fast RoaringBitmap of photo IDs matching all structured filters (for exact filtered vector search!).
    pub fn query_filtered_bitmap(&self, filter: &FilterCriteria) -> Result<(RoaringBitmap, Vec<i64>)> {
        let conn = self.read_conn();
        let mut wheres = Vec::new();
        let mut params_v: Vec<rusqlite::types::Value> = Vec::new();

        if !filter.include_deleted {
            wheres.push("p.is_deleted = 0".to_string());
        }
        if let Some(from) = filter.date_from_ms {
            params_v.push(from.into());
            wheres.push(format!("p.taken_at >= ?{}", params_v.len()));
        }
        if let Some(to) = filter.date_to_ms {
            params_v.push(to.into());
            wheres.push(format!("p.taken_at <= ?{}", params_v.len()));
        }
        if let Some(ref mt) = filter.media_type {
            params_v.push(mt.clone().into());
            wheres.push(format!("p.media_type = ?{}", params_v.len()));
        }
        if filter.favorite_only {
            wheres.push("p.is_favorite = 1".to_string());
        }
        if let Some(ref orient) = filter.orientation {
            match orient.as_str() {
                "landscape" => wheres.push("p.width > p.height".to_string()),
                "portrait" => wheres.push("p.height > p.width".to_string()),
                "square" => wheres.push("ABS(p.width - p.height) <= MAX(p.width, p.height) * 0.08".to_string()),
                _ => {}
            }
        }
        if let Some(ref cam) = filter.camera_like {
            params_v.push(format!("%{cam}%").into());
            let idx = params_v.len();
            wheres.push(format!(
                "(p.camera_model LIKE ?{idx} OR p.camera_make LIKE ?{idx})"
            ));
        }
        if let Some(ref lens) = filter.lens_like {
            params_v.push(format!("%{lens}%").into());
            wheres.push(format!("p.lens_model LIKE ?{}", params_v.len()));
        }
        if let Some(ref loc) = filter.location_like {
            params_v.push(format!("%{loc}%").into());
            let idx = params_v.len();
            wheres.push(format!(
                "(p.location_name LIKE ?{idx} OR p.city LIKE ?{idx} OR p.admin1 LIKE ?{idx} OR p.country LIKE ?{idx})"
            ));
        }
        if let Some(aid) = filter.album_id {
            params_v.push(aid.into());
            wheres.push(format!(
                "EXISTS (SELECT 1 FROM album_photos ap WHERE ap.photo_id = p.id AND ap.album_id = ?{})",
                params_v.len()
            ));
        }
        for &pid in &filter.person_ids {
            params_v.push(pid.into());
            wheres.push(format!(
                "EXISTS (SELECT 1 FROM faces f WHERE f.photo_id = p.id AND f.person_id = ?{})",
                params_v.len()
            ));
        }
        for &pid in &filter.exclude_person_ids {
            params_v.push(pid.into());
            wheres.push(format!(
                "NOT EXISTS (SELECT 1 FROM faces f WHERE f.photo_id = p.id AND f.person_id = ?{})",
                params_v.len()
            ));
        }
        for tag in &filter.tag_names {
            params_v.push(tag.clone().into());
            wheres.push(format!(
                "EXISTS (SELECT 1 FROM photo_tags pt JOIN tags t ON t.id = pt.tag_id WHERE pt.photo_id = p.id AND t.name = ?{} COLLATE NOCASE)",
                params_v.len()
            ));
        }
        for tag in &filter.exclude_tags {
            params_v.push(tag.clone().into());
            wheres.push(format!(
                "NOT EXISTS (SELECT 1 FROM photo_tags pt JOIN tags t ON t.id = pt.tag_id WHERE pt.photo_id = p.id AND t.name = ?{} COLLATE NOCASE)",
                params_v.len()
            ));
        }
        if let Some((min_lat, min_lon, max_lat, max_lon)) = filter.bbox {
            params_v.push(min_lat.into());
            let i1 = params_v.len();
            params_v.push(max_lat.into());
            let i2 = params_v.len();
            params_v.push(min_lon.into());
            let i3 = params_v.len();
            params_v.push(max_lon.into());
            let i4 = params_v.len();
            wheres.push(format!(
                "p.gps_lat BETWEEN ?{i1} AND ?{i2} AND p.gps_lon BETWEEN ?{i3} AND ?{i4}"
            ));
        }
        if let Some(mw) = filter.min_width {
            params_v.push(mw.into());
            wheres.push(format!("p.width >= ?{}", params_v.len()));
        }

        let where_clause = if wheres.is_empty() {
            "1=1".to_string()
        } else {
            wheres.join(" AND ")
        };
        let sql = format!("SELECT p.id FROM photos p WHERE {where_clause} ORDER BY p.taken_at DESC, p.id DESC");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(params_v.iter()), |r| {
            r.get::<_, i64>(0)
        })?;
        let mut bitmap = RoaringBitmap::new();
        let mut ordered = Vec::new();
        for r in rows {
            let id = r?;
            if let Ok(u) = u32::try_from(id) {
                bitmap.insert(u);
            }
            ordered.push(id);
        }
        Ok((bitmap, ordered))
    }

    pub fn update_photo_ocr(&self, photo_id: i64, ocr_text: &str) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET ocr_text = ?1, index_flags = index_flags | ?2 WHERE id = ?3",
            params![ocr_text, FLAG_OCR, photo_id],
        )?;
        Ok(())
    }

    pub fn set_photo_index_flag(&self, photo_id: i64, flag: i64) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET index_flags = index_flags | ?1 WHERE id = ?2",
            params![flag, photo_id],
        )?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn update_photo_thumbs(
        &self,
        photo_id: i64,
        width: i32,
        height: i32,
        thumbhash: Option<&str>,
        dominant_color: Option<&str>,
        thumb: Option<(u32, u64, u32)>,
        preview: Option<(u32, u64, u32)>,
    ) -> Result<()> {
        let aspect = if height > 0 {
            (width as f64 / height as f64).clamp(0.2, 5.0)
        } else {
            1.0
        };
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET width = ?1, height = ?2, aspect_ratio = ?3, thumbhash = COALESCE(?4, thumbhash),
                dominant_color = COALESCE(?5, dominant_color),
                thumb_pack_id = COALESCE(?6, thumb_pack_id), thumb_offset = COALESCE(?7, thumb_offset), thumb_len = COALESCE(?8, thumb_len),
                preview_pack_id = COALESCE(?9, preview_pack_id), preview_offset = COALESCE(?10, preview_offset), preview_len = COALESCE(?11, preview_len),
                index_flags = index_flags | ?12
             WHERE id = ?13",
            params![
                width,
                height,
                aspect,
                thumbhash,
                dominant_color,
                thumb.map(|t| t.0 as i64),
                thumb.map(|t| t.1 as i64),
                thumb.map(|t| t.2 as i64),
                preview.map(|t| t.0 as i64),
                preview.map(|t| t.1 as i64),
                preview.map(|t| t.2 as i64),
                FLAG_THUMB,
                photo_id
            ],
        )?;
        Ok(())
    }

    pub fn set_favorite(&self, ids: &[i64], favorite: bool) -> Result<usize> {
        let conn = self.writer.lock();
        let val = if favorite { 1 } else { 0 };
        let mut count = 0;
        for &id in ids {
            count += conn.execute("UPDATE photos SET is_favorite = ?1 WHERE id = ?2", params![val, id])?;
        }
        Ok(count)
    }

    pub fn soft_delete(&self, ids: &[i64]) -> Result<usize> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        let mut count = 0;
        for &id in ids {
            count += conn.execute(
                "UPDATE photos SET is_deleted = 1, deleted_at = ?1 WHERE id = ?2",
                params![now, id],
            )?;
        }
        Ok(count)
    }

    pub fn restore_photos(&self, ids: &[i64]) -> Result<usize> {
        let conn = self.writer.lock();
        let mut count = 0;
        for &id in ids {
            count += conn.execute(
                "UPDATE photos SET is_deleted = 0, deleted_at = NULL WHERE id = ?1",
                params![id],
            )?;
        }
        Ok(count)
    }

    pub fn permanently_delete(&self, ids: &[i64]) -> Result<Vec<String>> {
        let conn = self.writer.lock();
        let mut orig_paths = Vec::new();
        for &id in ids {
            if let Some(p) = conn
                .query_row("SELECT orig_path FROM photos WHERE id = ?1", params![id], |r| {
                    r.get::<_, String>(0)
                })
                .optional()?
            {
                orig_paths.push(p);
            }
            conn.execute("DELETE FROM photos WHERE id = ?1", params![id])?;
        }
        Ok(orig_paths)
    }

    pub fn empty_trash(&self) -> Result<(Vec<i64>, Vec<String>)> {
        let conn = self.writer.lock();
        let mut stmt = conn.prepare("SELECT id, orig_path FROM photos WHERE is_deleted = 1")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut ids = Vec::new();
        let mut paths = Vec::new();
        for r in rows {
            let (id, path) = r?;
            ids.push(id);
            paths.push(path);
        }
        drop(stmt);
        conn.execute("DELETE FROM photos WHERE is_deleted = 1", [])?;
        Ok((ids, paths))
    }

    pub fn batch_update_datetime_location(
        &self,
        ids: &[i64],
        taken_at: Option<i64>,
        gps: Option<(f64, f64, Option<String>, Option<String>, Option<String>, Option<String>)>,
    ) -> Result<usize> {
        let conn = self.writer.lock();
        let mut updated = 0;
        for &id in ids {
            if let Some(ts) = taken_at {
                let month = Self::month_key(ts);
                updated += conn.execute(
                    "UPDATE photos SET taken_at = ?1, taken_month = ?2 WHERE id = ?3",
                    params![ts, month, id],
                )?;
            }
            if let Some((lat, lon, ref country, ref admin1, ref city, ref loc_name)) = gps {
                updated += conn.execute(
                    "UPDATE photos SET gps_lat = ?1, gps_lon = ?2, country = ?3, admin1 = ?4, city = ?5, location_name = ?6, index_flags = index_flags | ?7 WHERE id = ?8",
                    params![lat, lon, country, admin1, city, loc_name, FLAG_GEO, id],
                )?;
            }
        }
        Ok(updated)
    }

    // ---- Tags ----

    pub fn add_tags_to_photos(&self, photo_ids: &[i64], tags: &[String]) -> Result<()> {
        let conn = self.writer.lock();
        for tag in tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            conn.execute("INSERT OR IGNORE INTO tags (name) VALUES (?1)", params![trimmed])?;
            let tag_id: i64 = conn.query_row(
                "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE",
                params![trimmed],
                |r| r.get(0),
            )?;
            for &pid in photo_ids {
                conn.execute(
                    "INSERT OR IGNORE INTO photo_tags (photo_id, tag_id) VALUES (?1, ?2)",
                    params![pid, tag_id],
                )?;
            }
        }
        Ok(())
    }

    pub fn remove_tag_from_photo(&self, photo_id: i64, tag_name: &str) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "DELETE FROM photo_tags WHERE photo_id = ?1 AND tag_id IN (SELECT id FROM tags WHERE name = ?2 COLLATE NOCASE)",
            params![photo_id, tag_name],
        )?;
        Ok(())
    }

    pub fn get_photo_tags(&self, photo_id: i64) -> Result<Vec<String>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT t.name FROM tags t JOIN photo_tags pt ON pt.tag_id = t.id WHERE pt.photo_id = ?1 ORDER BY t.name",
        )?;
        let rows = stmt.query_map(params![photo_id], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_tags(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT t.name, COUNT(pt.photo_id) as cnt FROM tags t
             LEFT JOIN photo_tags pt ON pt.tag_id = t.id
             LEFT JOIN photos p ON p.id = pt.photo_id AND p.is_deleted = 0
             GROUP BY t.id HAVING cnt > 0 ORDER BY cnt DESC, t.name ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- Albums ----

    pub fn create_album(
        &self,
        name: &str,
        description: Option<&str>,
        is_smart: bool,
        smart_query: Option<&str>,
    ) -> Result<i64> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO albums (name, description, is_smart, smart_query, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![name.trim(), description, if is_smart { 1 } else { 0 }, smart_query, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn find_or_create_album(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        let conn = self.writer.lock();
        if let Some(id) = conn
            .query_row(
                "SELECT id FROM albums WHERE name = ?1 AND is_smart = 0 LIMIT 1",
                params![trimmed],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            return Ok(id);
        }
        let now = Utc::now().timestamp_millis();
        conn.execute(
            "INSERT INTO albums (name, is_smart, created_at, updated_at) VALUES (?1, 0, ?2, ?2)",
            params![trimmed, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_albums(&self) -> Result<Vec<AlbumRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT a.id, a.name, a.description,
                    COALESCE(a.cover_photo_id, (SELECT ap.photo_id FROM album_photos ap JOIN photos p ON p.id = ap.photo_id WHERE ap.album_id = a.id AND p.is_deleted = 0 ORDER BY p.taken_at DESC LIMIT 1)),
                    a.is_smart, a.smart_query,
                    (SELECT COUNT(*) FROM album_photos ap JOIN photos p ON p.id = ap.photo_id WHERE ap.album_id = a.id AND p.is_deleted = 0),
                    a.created_at, a.updated_at
             FROM albums a ORDER BY a.is_smart DESC, a.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(AlbumRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                cover_photo_id: r.get(3)?,
                is_smart: r.get::<_, i64>(4)? != 0,
                smart_query: r.get(5)?,
                photo_count: r.get(6)?,
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn add_photos_to_album(&self, album_id: i64, photo_ids: &[i64]) -> Result<usize> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        let mut added = 0;
        for &pid in photo_ids {
            added += conn.execute(
                "INSERT OR IGNORE INTO album_photos (album_id, photo_id, added_at) VALUES (?1, ?2, ?3)",
                params![album_id, pid, now],
            )?;
        }
        conn.execute(
            "UPDATE albums SET updated_at = ?1 WHERE id = ?2",
            params![now, album_id],
        )?;
        Ok(added)
    }

    pub fn remove_photos_from_album(&self, album_id: i64, photo_ids: &[i64]) -> Result<usize> {
        let conn = self.writer.lock();
        let mut removed = 0;
        for &pid in photo_ids {
            removed += conn.execute(
                "DELETE FROM album_photos WHERE album_id = ?1 AND photo_id = ?2",
                params![album_id, pid],
            )?;
        }
        Ok(removed)
    }

    pub fn delete_album(&self, album_id: i64) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute("DELETE FROM albums WHERE id = ?1", params![album_id])?;
        Ok(())
    }

    pub fn get_photo_albums(&self, photo_id: i64) -> Result<Vec<(i64, String)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT a.id, a.name FROM albums a JOIN album_photos ap ON ap.album_id = a.id WHERE ap.photo_id = ?1",
        )?;
        let rows = stmt.query_map(params![photo_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- People & Faces ----

    pub fn create_person(&self, name: Option<&str>) -> Result<i64> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO people (name, created_at) VALUES (?1, ?2)",
            params![name, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn insert_face(
        &self,
        photo_id: i64,
        person_id: Option<i64>,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        score: f64,
        thumb: Option<(u32, u64, u32)>,
    ) -> Result<i64> {
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO faces (photo_id, person_id, x, y, w, h, score, thumb_pack_id, thumb_offset, thumb_len)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                photo_id,
                person_id,
                x,
                y,
                w,
                h,
                score,
                thumb.map(|t| t.0 as i64),
                thumb.map(|t| t.1 as i64),
                thumb.map(|t| t.2 as i64),
            ],
        )?;
        let fid = conn.last_insert_rowid();
        if let Some(pid) = person_id {
            conn.execute(
                "UPDATE people SET cover_face_id = COALESCE(cover_face_id, ?1) WHERE id = ?2",
                params![fid, pid],
            )?;
        }
        Ok(fid)
    }

    pub fn clear_faces_for_photo(&self, photo_id: i64) -> Result<Vec<i64>> {
        let conn = self.writer.lock();
        let mut stmt = conn.prepare("SELECT id FROM faces WHERE photo_id = ?1")?;
        let ids: Vec<i64> = stmt
            .query_map(params![photo_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        conn.execute("DELETE FROM faces WHERE photo_id = ?1", params![photo_id])?;
        Ok(ids)
    }

    pub fn get_face(&self, face_id: i64) -> Result<Option<FaceRecord>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT f.id, f.photo_id, f.person_id, pe.name, f.x, f.y, f.w, f.h, f.score, f.thumb_pack_id, f.thumb_offset, f.thumb_len
                 FROM faces f LEFT JOIN people pe ON pe.id = f.person_id WHERE f.id = ?1",
                params![face_id],
                |r| {
                    Ok(FaceRecord {
                        id: r.get(0)?,
                        photo_id: r.get(1)?,
                        person_id: r.get(2)?,
                        person_name: r.get(3)?,
                        x: r.get(4)?,
                        y: r.get(5)?,
                        w: r.get(6)?,
                        h: r.get(7)?,
                        score: r.get(8)?,
                        thumb_pack_id: r.get::<_, Option<i64>>(9)?.map(|v| v as u32),
                        thumb_offset: r.get::<_, Option<i64>>(10)?.map(|v| v as u64),
                        thumb_len: r.get::<_, Option<i64>>(11)?.map(|v| v as u32),
                    })
                },
            )
            .optional()?)
    }

    pub fn get_photo_faces(&self, photo_id: i64) -> Result<Vec<FaceRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT f.id, f.photo_id, f.person_id, pe.name, f.x, f.y, f.w, f.h, f.score, f.thumb_pack_id, f.thumb_offset, f.thumb_len
             FROM faces f LEFT JOIN people pe ON pe.id = f.person_id WHERE f.photo_id = ?1 ORDER BY f.x ASC",
        )?;
        let rows = stmt.query_map(params![photo_id], |r| {
            Ok(FaceRecord {
                id: r.get(0)?,
                photo_id: r.get(1)?,
                person_id: r.get(2)?,
                person_name: r.get(3)?,
                x: r.get(4)?,
                y: r.get(5)?,
                w: r.get(6)?,
                h: r.get(7)?,
                score: r.get(8)?,
                thumb_pack_id: r.get::<_, Option<i64>>(9)?.map(|v| v as u32),
                thumb_offset: r.get::<_, Option<i64>>(10)?.map(|v| v as u64),
                thumb_len: r.get::<_, Option<i64>>(11)?.map(|v| v as u32),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_person_id_by_face(&self, face_id: i64) -> Result<Option<i64>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT person_id FROM faces WHERE id = ?1",
                params![face_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn list_people(&self) -> Result<Vec<PersonRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT pe.id, pe.name,
                    COALESCE(pe.cover_face_id, (SELECT f2.id FROM faces f2 WHERE f2.person_id = pe.id ORDER BY f2.score DESC LIMIT 1)),
                    COUNT(f.id) as face_cnt,
                    COUNT(DISTINCT f.photo_id) as photo_cnt,
                    pe.hidden
             FROM people pe
             JOIN faces f ON f.person_id = pe.id
             JOIN photos p ON p.id = f.photo_id AND p.is_deleted = 0
             GROUP BY pe.id
             ORDER BY (pe.name IS NOT NULL) DESC, photo_cnt DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(PersonRecord {
                id: r.get(0)?,
                name: r.get(1)?,
                cover_face_id: r.get(2)?,
                face_count: r.get(3)?,
                photo_count: r.get(4)?,
                hidden: r.get::<_, i64>(5)? != 0,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn rename_person(&self, person_id: i64, name: &str) -> Result<()> {
        let conn = self.writer.lock();
        let val = if name.trim().is_empty() {
            None
        } else {
            Some(name.trim())
        };
        conn.execute(
            "UPDATE people SET name = ?1 WHERE id = ?2",
            params![val, person_id],
        )?;
        Ok(())
    }

    pub fn merge_people(&self, source_id: i64, target_id: i64) -> Result<()> {
        if source_id == target_id {
            return Ok(());
        }
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE faces SET person_id = ?1 WHERE person_id = ?2",
            params![target_id, source_id],
        )?;
        conn.execute("DELETE FROM people WHERE id = ?1", params![source_id])?;
        Ok(())
    }

    #[allow(dead_code)]
    pub fn find_people_by_name_exact_or_prefix(&self, q: &str) -> Result<Vec<(i64, String)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, name FROM people WHERE name IS NOT NULL AND name LIKE ?1 COLLATE NOCASE LIMIT 10",
        )?;
        let rows = stmt.query_map(params![format!("%{q}%")], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_named_people(&self) -> Result<Vec<(i64, String)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare("SELECT id, name FROM people WHERE name IS NOT NULL")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- Jobs Queue ----

    pub fn enqueue_job(&self, photo_id: i64, stage: &str, priority: i32) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO jobs (photo_id, stage, priority, status, attempts, error, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'pending', 0, NULL, ?4, ?4)
             ON CONFLICT(photo_id, stage) DO UPDATE SET
                status = 'pending', priority = MAX(priority, excluded.priority), error = NULL, updated_at = excluded.updated_at",
            params![photo_id, stage, priority, now],
        )?;
        Ok(())
    }

    pub fn reset_running_jobs(&self) -> Result<usize> {
        let conn = self.writer.lock();
        Ok(conn.execute(
            "UPDATE jobs SET status = 'pending' WHERE status = 'running'",
            [],
        )?)
    }

    pub fn dequeue_job(&self, allowed_stages: &[&str]) -> Result<Option<JobRecord>> {
        if allowed_stages.is_empty() {
            return Ok(None);
        }
        let conn = self.writer.lock();
        let ph = vec!["?"; allowed_stages.len()].join(",");
        let sql = format!(
            "SELECT j.id, j.photo_id, j.stage, j.priority, j.status, j.attempts, j.error
             FROM jobs j
             JOIN photos p ON p.id = j.photo_id AND p.is_deleted = 0
             WHERE j.status = 'pending' AND j.stage IN ({ph})
             ORDER BY j.priority DESC, j.id ASC
             LIMIT 1"
        );
        let job = conn
            .query_row(&sql, rusqlite::params_from_iter(allowed_stages.iter()), |r| {
                Ok(JobRecord {
                    id: r.get(0)?,
                    photo_id: r.get(1)?,
                    stage: r.get(2)?,
                    priority: r.get(3)?,
                    status: r.get(4)?,
                    attempts: r.get(5)?,
                    error: r.get(6)?,
                })
            })
            .optional()?;

        if let Some(ref j) = job {
            let now = Utc::now().timestamp_millis();
            conn.execute(
                "UPDATE jobs SET status = 'running', attempts = attempts + 1, updated_at = ?1 WHERE id = ?2",
                params![now, j.id],
            )?;
        }
        Ok(job)
    }

    pub fn complete_job(&self, job_id: i64) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE jobs SET status = 'done', error = NULL, updated_at = ?1 WHERE id = ?2",
            params![now, job_id],
        )?;
        Ok(())
    }

    pub fn fail_job(&self, job_id: i64, err: &str, max_attempts: i32) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE jobs SET status = CASE WHEN attempts >= ?1 THEN 'failed' ELSE 'pending' END,
                error = ?2, updated_at = ?3 WHERE id = ?4",
            params![max_attempts, err, now, job_id],
        )?;
        Ok(())
    }

    pub fn enqueue_missing_stage_jobs(&self, stage: &str, flag_bit: i64, priority: i32) -> Result<usize> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        let n = conn.execute(
            "INSERT OR IGNORE INTO jobs (photo_id, stage, priority, status, attempts, created_at, updated_at)
             SELECT id, ?1, ?2, 'pending', 0, ?3, ?3 FROM photos WHERE is_deleted = 0 AND (index_flags & ?4) = 0",
            params![stage, priority, now, flag_bit],
        )?;
        Ok(n)
    }

    pub fn get_job_stage_counts(&self) -> Result<Vec<(String, String, i64)>> {
        let conn = self.read_conn();
        let mut stmt =
            conn.prepare("SELECT stage, status, COUNT(*) FROM jobs GROUP BY stage, status")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- Map Clusters ----

    pub fn get_map_clusters(&self, zoom: i32, bbox: Option<(f64, f64, f64, f64)>) -> Result<Vec<MapCluster>> {
        let conn = self.read_conn();
        // Grid size adapts to zoom level for instant SQL-side clustering even at 1M geotagged photos
        let cell = match zoom {
            ..=2 => 10.0,
            3..=4 => 4.0,
            5..=6 => 1.5,
            7..=8 => 0.4,
            9..=10 => 0.12,
            11..=12 => 0.03,
            _ => 0.006,
        };
        let mut where_sql = "is_deleted = 0 AND gps_lat IS NOT NULL AND gps_lon IS NOT NULL".to_string();
        let mut p: Vec<rusqlite::types::Value> = vec![cell.into()];
        if let Some((min_lat, min_lon, max_lat, max_lon)) = bbox {
            p.push(min_lat.into());
            p.push(max_lat.into());
            p.push(min_lon.into());
            p.push(max_lon.into());
            where_sql.push_str(" AND gps_lat BETWEEN ?2 AND ?3 AND gps_lon BETWEEN ?4 AND ?5");
        }
        let sql = format!(
            "SELECT AVG(gps_lat), AVG(gps_lon), COUNT(*), MAX(id), MAX(location_name)
             FROM photos
             WHERE {where_sql}
             GROUP BY CAST(((gps_lat + 90.0) / ?1) AS INTEGER), CAST(((gps_lon + 180.0) / ?1) AS INTEGER)
             ORDER BY COUNT(*) DESC
             LIMIT 400"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p.iter()), |r| {
            Ok(MapCluster {
                lat: r.get(0)?,
                lon: r.get(1)?,
                count: r.get(2)?,
                sample_photo_id: r.get(3)?,
                label: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- Autocomplete & Metadata Suggestions ----

    pub fn list_distinct_locations(&self, prefix: &str, limit: usize) -> Result<Vec<(String, i64)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT location_name, COUNT(*) as c FROM photos
             WHERE is_deleted = 0 AND location_name IS NOT NULL AND location_name LIKE ?1
             GROUP BY location_name ORDER BY c DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![format!("%{prefix}%"), limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_distinct_cameras(&self, prefix: &str, limit: usize) -> Result<Vec<(String, i64)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT camera_model, COUNT(*) as c FROM photos
             WHERE is_deleted = 0 AND camera_model IS NOT NULL AND camera_model LIKE ?1
             GROUP BY camera_model ORDER BY c DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![format!("%{prefix}%"), limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn record_search_history(&self, query: &str) -> Result<()> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO search_history (query, used_at, hits) VALUES (?1, ?2, 1)
             ON CONFLICT(query) DO UPDATE SET used_at = excluded.used_at, hits = hits + 1",
            params![q, now],
        )?;
        Ok(())
    }

    pub fn get_search_history(&self, prefix: &str, limit: usize) -> Result<Vec<String>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT query FROM search_history WHERE query LIKE ?1 ORDER BY used_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![format!("%{prefix}%"), limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ---- Upload Sessions ----

    pub fn create_upload_session(
        &self,
        id: &str,
        filename: &str,
        blake3: Option<&str>,
        total_size: i64,
        album_id: Option<i64>,
        last_modified_ms: Option<i64>,
        cloud_asset_id: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO upload_sessions (id, filename, blake3, total_size, received_bytes, album_id, last_modified_ms, cloud_asset_id, created_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, ?7, ?8)",
            params![id, filename, blake3, total_size, album_id, last_modified_ms, cloud_asset_id, now],
        )?;
        Ok(())
    }

    pub fn get_upload_session(&self, id: &str) -> Result<Option<UploadSessionRecord>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id, filename, blake3, total_size, received_bytes, album_id, last_modified_ms, cloud_asset_id, created_at
                 FROM upload_sessions WHERE id = ?1",
                params![id],
                |r| {
                    Ok(UploadSessionRecord {
                        id: r.get(0)?,
                        filename: r.get(1)?,
                        blake3: r.get(2)?,
                        total_size: r.get(3)?,
                        received_bytes: r.get(4)?,
                        album_id: r.get(5)?,
                        last_modified_ms: r.get(6)?,
                        cloud_asset_id: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// Find an existing interrupted upload session for the exact same file (filename + size + mtime)
    /// so browser refresh, network drop, or server restart resumes seamlessly from received_bytes!
    pub fn find_resumable_upload_session(
        &self,
        filename: &str,
        total_size: i64,
        last_modified_ms: Option<i64>,
    ) -> Result<Option<UploadSessionRecord>> {
        let conn = self.read_conn();
        let row = if let Some(mtime) = last_modified_ms {
            conn.query_row(
                "SELECT id, filename, blake3, total_size, received_bytes, album_id, last_modified_ms, cloud_asset_id, created_at
                 FROM upload_sessions
                 WHERE filename = ?1 AND total_size = ?2 AND last_modified_ms = ?3
                 ORDER BY received_bytes DESC, created_at DESC LIMIT 1",
                params![filename, total_size, mtime],
                |r| {
                    Ok(UploadSessionRecord {
                        id: r.get(0)?,
                        filename: r.get(1)?,
                        blake3: r.get(2)?,
                        total_size: r.get(3)?,
                        received_bytes: r.get(4)?,
                        album_id: r.get(5)?,
                        last_modified_ms: r.get(6)?,
                        cloud_asset_id: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()?
        } else {
            conn.query_row(
                "SELECT id, filename, blake3, total_size, received_bytes, album_id, last_modified_ms, cloud_asset_id, created_at
                 FROM upload_sessions
                 WHERE filename = ?1 AND total_size = ?2
                 ORDER BY received_bytes DESC, created_at DESC LIMIT 1",
                params![filename, total_size],
                |r| {
                    Ok(UploadSessionRecord {
                        id: r.get(0)?,
                        filename: r.get(1)?,
                        blake3: r.get(2)?,
                        total_size: r.get(3)?,
                        received_bytes: r.get(4)?,
                        album_id: r.get(5)?,
                        last_modified_ms: r.get(6)?,
                        cloud_asset_id: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                },
            )
            .optional()?
        };
        Ok(row)
    }

    pub fn list_upload_sessions(&self) -> Result<Vec<UploadSessionRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, filename, blake3, total_size, received_bytes, album_id, last_modified_ms, cloud_asset_id, created_at
             FROM upload_sessions ORDER BY created_at DESC LIMIT 200",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UploadSessionRecord {
                    id: r.get(0)?,
                    filename: r.get(1)?,
                    blake3: r.get(2)?,
                    total_size: r.get(3)?,
                    received_bytes: r.get(4)?,
                    album_id: r.get(5)?,
                    last_modified_ms: r.get(6)?,
                    cloud_asset_id: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_upload_received(&self, id: &str, received_bytes: i64) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE upload_sessions SET received_bytes = MAX(received_bytes, ?1) WHERE id = ?2",
            params![received_bytes, id],
        )?;
        Ok(())
    }

    pub fn delete_upload_session(&self, id: &str) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute("DELETE FROM upload_sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---- Stats & Fulltext Rebuild Support ----

    pub fn get_stats(&self) -> Result<LibraryStats> {
        let conn = self.read_conn();
        let mut s = LibraryStats::default();
        conn.query_row(
            "SELECT
                COUNT(CASE WHEN is_deleted = 0 THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND media_type = 'video' THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND media_type = 'raw' THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND is_favorite = 1 THEN 1 END),
                COUNT(CASE WHEN is_deleted = 1 THEN 1 END),
                COALESCE(SUM(CASE WHEN is_deleted = 0 THEN file_size ELSE 0 END), 0),
                COUNT(CASE WHEN is_deleted = 0 AND (index_flags & ?1) != 0 THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND (index_flags & ?2) != 0 THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND (index_flags & ?3) != 0 THEN 1 END),
                COUNT(CASE WHEN is_deleted = 0 AND (index_flags & ?4) != 0 THEN 1 END)
             FROM photos",
            params![FLAG_CLIP, FLAG_OCR, FLAG_FACE, FLAG_VISUAL],
            |r| {
                s.total_photos = r.get(0)?;
                s.total_videos = r.get(1)?;
                s.total_raws = r.get(2)?;
                s.total_favorites = r.get(3)?;
                s.total_trash = r.get(4)?;
                s.total_bytes = r.get(5)?;
                s.indexed_clip = r.get(6)?;
                s.indexed_ocr = r.get(7)?;
                s.indexed_face = r.get(8)?;
                s.indexed_visual = r.get(9)?;
                Ok(())
            },
        )?;
        s.total_albums = conn.query_row("SELECT COUNT(*) FROM albums", [], |r| r.get(0))?;
        s.total_people = conn.query_row(
            "SELECT COUNT(DISTINCT person_id) FROM faces WHERE person_id IS NOT NULL",
            [],
            |r| r.get(0),
        )?;
        s.total_faces = conn.query_row("SELECT COUNT(*) FROM faces", [], |r| r.get(0))?;
        s.total_tags = conn.query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?;
        s.pending_jobs = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status IN ('pending', 'running')",
            [],
            |r| r.get(0),
        )?;
        s.failed_jobs = conn.query_row(
            "SELECT COUNT(*) FROM jobs WHERE status = 'failed'",
            [],
            |r| r.get(0),
        )?;
        Ok(s)
    }

    pub fn list_all_active_photo_ids(&self) -> Result<Vec<i64>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare("SELECT id FROM photos WHERE is_deleted = 0 ORDER BY id ASC")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Return subset of candidate photo IDs that are dense text documents/screenshots (OCR >= min_chars).
    pub fn find_dense_ocr_subset(
        &self,
        ids: &[u64],
        min_chars: usize,
    ) -> Result<std::collections::HashSet<u64>> {
        let mut out = std::collections::HashSet::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_conn();
        for chunk in ids.chunks(400) {
            let ph = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT id FROM photos WHERE id IN ({ph}) AND LENGTH(COALESCE(ocr_text, '')) >= ?{}",
                chunk.len() + 1
            );
            let mut vals: Vec<rusqlite::types::Value> =
                chunk.iter().map(|&id| (id as i64).into()).collect();
            vals.push((min_chars as i64).into());
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |r| {
                r.get::<_, i64>(0)
            })?;
            for r in rows {
                out.insert(r? as u64);
            }
        }
        Ok(out)
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT value FROM kv_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    // ---- Video Keyframes ----

    pub fn clear_video_frames(&self, photo_id: i64) -> Result<Vec<i64>> {
        let conn = self.writer.lock();
        let mut stmt = conn.prepare("SELECT id FROM video_frames WHERE photo_id = ?1")?;
        let ids: Vec<i64> = stmt
            .query_map(params![photo_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        drop(stmt);
        conn.execute("DELETE FROM video_frames WHERE photo_id = ?1", params![photo_id])?;
        Ok(ids)
    }

    pub fn insert_video_frame(
        &self,
        photo_id: i64,
        timestamp_ms: i64,
        ocr_text: Option<&str>,
        thumb: Option<(u32, u64, u32)>,
    ) -> Result<i64> {
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO video_frames (photo_id, timestamp_ms, ocr_text, thumb_pack_id, thumb_offset, thumb_len)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                photo_id,
                timestamp_ms,
                ocr_text,
                thumb.map(|t| t.0 as i64),
                thumb.map(|t| t.1 as i64),
                thumb.map(|t| t.2 as i64),
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn get_video_frames(&self, photo_id: i64) -> Result<Vec<VideoFrameRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, photo_id, timestamp_ms, ocr_text, thumb_pack_id, thumb_offset, thumb_len
             FROM video_frames WHERE photo_id = ?1 ORDER BY timestamp_ms ASC",
        )?;
        let rows = stmt.query_map(params![photo_id], |r| {
            Ok(VideoFrameRecord {
                id: r.get(0)?,
                photo_id: r.get(1)?,
                timestamp_ms: r.get(2)?,
                ocr_text: r.get(3)?,
                thumb_pack_id: r.get::<_, Option<i64>>(4)?.map(|v| v as u32),
                thumb_offset: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                thumb_len: r.get::<_, Option<i64>>(6)?.map(|v| v as u32),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_video_frame(&self, frame_id: i64) -> Result<Option<VideoFrameRecord>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id, photo_id, timestamp_ms, ocr_text, thumb_pack_id, thumb_offset, thumb_len
                 FROM video_frames WHERE id = ?1",
                params![frame_id],
                |r| {
                    Ok(VideoFrameRecord {
                        id: r.get(0)?,
                        photo_id: r.get(1)?,
                        timestamp_ms: r.get(2)?,
                        ocr_text: r.get(3)?,
                        thumb_pack_id: r.get::<_, Option<i64>>(4)?.map(|v| v as u32),
                        thumb_offset: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                        thumb_len: r.get::<_, Option<i64>>(6)?.map(|v| v as u32),
                    })
                },
            )
            .optional()?)
    }

    /// Map video_frame IDs -> (photo_id, timestamp_ms, has_dense_ocr) for active non-deleted videos.
    pub fn map_video_frames_to_photos(
        &self,
        frame_ids: &[u64],
    ) -> Result<std::collections::HashMap<u64, (i64, i64, bool)>> {
        let mut out = std::collections::HashMap::new();
        if frame_ids.is_empty() {
            return Ok(out);
        }
        let conn = self.read_conn();
        for chunk in frame_ids.chunks(400) {
            let ph = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT vf.id, vf.photo_id, vf.timestamp_ms, LENGTH(COALESCE(vf.ocr_text, '')) >= 20
                 FROM video_frames vf
                 JOIN photos p ON p.id = vf.photo_id AND p.is_deleted = 0
                 WHERE vf.id IN ({ph})"
            );
            let vals: Vec<rusqlite::types::Value> =
                chunk.iter().map(|&id| (id as i64).into()).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                ))
            })?;
            for r in rows {
                let (fid, pid, ts, dense_ocr) = r?;
                out.insert(fid, (pid, ts, dense_ocr));
            }
        }
        Ok(out)
    }

    /// Find the first video keyframe timestamp whose OCR text contains any query token.
    pub fn find_ocr_matching_video_timestamp(
        &self,
        photo_id: i64,
        query: &str,
    ) -> Result<Option<i64>> {
        let conn = self.read_conn();
        let terms: Vec<String> = query
            .split(|c: char| c.is_whitespace() || c.is_ascii_punctuation())
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if terms.is_empty() {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT timestamp_ms, ocr_text FROM video_frames WHERE photo_id = ?1 AND ocr_text IS NOT NULL ORDER BY timestamp_ms ASC",
        )?;
        let rows = stmt.query_map(params![photo_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for r in rows {
            let (ts, txt) = r?;
            let lower = txt.to_lowercase();
            if terms.iter().any(|t| lower.contains(t.as_str())) {
                return Ok(Some(ts));
            }
        }
        Ok(None)
    }

    /// List all video_frame IDs belonging to a set of photos (for cleanup on permanent delete).
    pub fn list_video_frame_ids_for_photos(&self, photo_ids: &[i64]) -> Result<Vec<i64>> {
        if photo_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.read_conn();
        let mut out = Vec::new();
        for chunk in photo_ids.chunks(400) {
            let ph = vec!["?"; chunk.len()].join(",");
            let sql = format!("SELECT id FROM video_frames WHERE photo_id IN ({ph})");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| r.get(0))?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    // ---- Backup & Restore Persistence ----

    /// Export a 100% transaction-consistent online hot copy of SQLite DB (safe under WAL mode!).
    pub fn vacuum_into_file(&self, dest: &Path) -> Result<()> {
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        let dest_str = dest.to_string_lossy().to_string();
        let conn = self.writer.lock();
        conn.execute("VACUUM INTO ?1", params![dest_str])
            .with_context(|| format!("SQLite VACUUM INTO failed for {}", dest.display()))?;
        Ok(())
    }

    pub fn list_all_active_photos_for_backup(&self) -> Result<Vec<BackupPhotoRow>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, blake3, orig_path, filename, file_size, media_type, taken_at
             FROM photos WHERE is_deleted = 0 ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(BackupPhotoRow {
                    id: r.get(0)?,
                    blake3: r.get(1)?,
                    orig_path: r.get(2)?,
                    filename: r.get(3)?,
                    file_size: r.get(4)?,
                    media_type: r.get(5)?,
                    taken_at: r.get(6)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn map_backup_target(r: &rusqlite::Row<'_>) -> rusqlite::Result<BackupTargetRecord> {
        let pass: Option<String> = r.get(7)?;
        let has_password = pass.as_deref().map(|s| !s.is_empty()).unwrap_or(false);
        Ok(BackupTargetRecord {
            id: r.get(0)?,
            name: r.get(1)?,
            kind: r.get(2)?,
            remote_path: r.get(3)?,
            ftp_host: r.get(4)?,
            ftp_port: r.get(5)?,
            ftp_user: r.get(6)?,
            ftp_pass: pass,
            has_password,
            include_indexes: r.get::<_, i64>(8)? != 0,
            schedule_enabled: r.get::<_, i64>(9)? != 0,
            schedule_interval_hours: r.get(10)?,
            schedule_hour: r.get(11)?,
            retention_count: r.get(12)?,
            last_backup_at: r.get(13)?,
            last_status: r.get(14)?,
            last_snapshot_id: r.get(15)?,
            created_at: r.get(16)?,
            updated_at: r.get(17)?,
        })
    }

    pub fn list_backup_targets(&self) -> Result<Vec<BackupTargetRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, kind, remote_path, ftp_host, ftp_port, ftp_user, ftp_pass,
                    include_indexes, schedule_enabled, schedule_interval_hours, schedule_hour,
                    retention_count, last_backup_at, last_status, last_snapshot_id, created_at, updated_at
             FROM backup_targets ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], Self::map_backup_target)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_backup_target(&self, id: i64) -> Result<Option<BackupTargetRecord>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id, name, kind, remote_path, ftp_host, ftp_port, ftp_user, ftp_pass,
                        include_indexes, schedule_enabled, schedule_interval_hours, schedule_hour,
                        retention_count, last_backup_at, last_status, last_snapshot_id, created_at, updated_at
                 FROM backup_targets WHERE id = ?1",
                params![id],
                Self::map_backup_target,
            )
            .optional()?)
    }

    pub fn create_backup_target(&self, inp: &BackupTargetInput) -> Result<BackupTargetRecord> {
        let now = Utc::now().timestamp_millis();
        let kind = if inp.kind.eq_ignore_ascii_case("ftp") {
            "ftp"
        } else {
            "local"
        };
        let ftp_port = inp.ftp_port.unwrap_or(21).clamp(1, 65535);
        let interval = inp.schedule_interval_hours.clamp(1, 720);
        let hour = inp.schedule_hour.clamp(-1, 23);
        let retention = inp.retention_count.clamp(0, 365);

        let id = {
            let conn = self.writer.lock();
            conn.execute(
                "INSERT INTO backup_targets (
                    name, kind, remote_path, ftp_host, ftp_port, ftp_user, ftp_pass,
                    include_indexes, schedule_enabled, schedule_interval_hours, schedule_hour,
                    retention_count, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    inp.name.trim(),
                    kind,
                    inp.remote_path.trim(),
                    inp.ftp_host.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    ftp_port,
                    inp.ftp_user.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    inp.ftp_pass.as_deref().filter(|s| !s.is_empty()),
                    inp.include_indexes as i64,
                    inp.schedule_enabled as i64,
                    interval,
                    hour,
                    retention,
                    now,
                    now,
                ],
            )?;
            conn.last_insert_rowid()
        };
        self.get_backup_target(id)?
            .ok_or_else(|| anyhow::anyhow!("Failed to load created backup target"))
    }

    pub fn update_backup_target(&self, id: i64, inp: &BackupTargetInput) -> Result<Option<BackupTargetRecord>> {
        let Some(existing) = self.get_backup_target(id)? else {
            return Ok(None);
        };
        let now = Utc::now().timestamp_millis();
        let kind = if inp.kind.eq_ignore_ascii_case("ftp") {
            "ftp"
        } else {
            "local"
        };
        let ftp_port = inp.ftp_port.unwrap_or(21).clamp(1, 65535);
        let interval = inp.schedule_interval_hours.clamp(1, 720);
        let hour = inp.schedule_hour.clamp(-1, 23);
        let retention = inp.retention_count.clamp(0, 365);
        // Keep existing password if caller omits or passes empty string during edit
        let final_pass = match inp.ftp_pass.as_deref() {
            Some(p) if !p.is_empty() => Some(p.to_string()),
            _ => existing.ftp_pass,
        };
        let path_changed = existing.kind != kind
            || existing.remote_path != inp.remote_path.trim()
            || existing.ftp_host != inp.ftp_host.as_deref().map(|s| s.trim().to_string());

        {
            let conn = self.writer.lock();
            conn.execute(
                "UPDATE backup_targets SET
                    name = ?1, kind = ?2, remote_path = ?3, ftp_host = ?4, ftp_port = ?5,
                    ftp_user = ?6, ftp_pass = ?7, include_indexes = ?8, schedule_enabled = ?9,
                    schedule_interval_hours = ?10, schedule_hour = ?11, retention_count = ?12,
                    updated_at = ?13
                 WHERE id = ?14",
                params![
                    inp.name.trim(),
                    kind,
                    inp.remote_path.trim(),
                    inp.ftp_host.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    ftp_port,
                    inp.ftp_user.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                    final_pass.as_deref(),
                    inp.include_indexes as i64,
                    inp.schedule_enabled as i64,
                    interval,
                    hour,
                    retention,
                    now,
                    id,
                ],
            )?;
            // If destination endpoint changed, clear cached synced-object map so next run reconciles cleanly
            if path_changed {
                conn.execute(
                    "DELETE FROM backup_synced_objects WHERE target_id = ?1",
                    params![id],
                )?;
            }
        }
        self.get_backup_target(id)
    }

    pub fn delete_backup_target(&self, id: i64) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute("DELETE FROM backup_targets WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn update_backup_target_status(
        &self,
        id: i64,
        last_backup_at: Option<i64>,
        status: &str,
        snapshot_id: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE backup_targets
             SET last_backup_at = COALESCE(?1, last_backup_at),
                 last_status = ?2,
                 last_snapshot_id = COALESCE(?3, last_snapshot_id),
                 updated_at = ?4
             WHERE id = ?5",
            params![last_backup_at, status, snapshot_id, now, id],
        )?;
        Ok(())
    }

    pub fn get_synced_objects_map(&self, target_id: i64) -> Result<std::collections::HashMap<String, String>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT blake3, remote_rel_path FROM backup_synced_objects WHERE target_id = ?1",
        )?;
        let rows = stmt.query_map(params![target_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut map = std::collections::HashMap::new();
        for r in rows {
            let (k, v) = r?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn record_synced_object(
        &self,
        target_id: i64,
        blake3: &str,
        remote_rel_path: &str,
        file_size: i64,
    ) -> Result<()> {
        let now = Utc::now().timestamp_millis();
        let conn = self.writer.lock();
        conn.execute(
            "INSERT OR REPLACE INTO backup_synced_objects (target_id, blake3, remote_rel_path, file_size, synced_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![target_id, blake3, remote_rel_path, file_size, now],
        )?;
        Ok(())
    }

    pub fn remove_synced_objects(&self, target_id: i64, blake3s: &[String]) -> Result<()> {
        if blake3s.is_empty() {
            return Ok(());
        }
        let conn = self.writer.lock();
        for b in blake3s {
            conn.execute(
                "DELETE FROM backup_synced_objects WHERE target_id = ?1 AND blake3 = ?2",
                params![target_id, b],
            )?;
        }
        Ok(())
    }

    pub fn record_backup_run(&self, run: &BackupRunRecord) -> Result<i64> {
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO backup_runs (
                target_id, target_name, kind, snapshot_id, status, include_indexes,
                total_files, transferred_files, transferred_bytes, skipped_files,
                message, started_at, finished_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                run.target_id,
                run.target_name,
                run.kind,
                run.snapshot_id.as_deref(),
                run.status,
                run.include_indexes as i64,
                run.total_files,
                run.transferred_files,
                run.transferred_bytes,
                run.skipped_files,
                run.message.as_deref(),
                run.started_at,
                run.finished_at,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_backup_runs(&self, limit: usize) -> Result<Vec<BackupRunRecord>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, target_id, target_name, kind, snapshot_id, status, include_indexes,
                    total_files, transferred_files, transferred_bytes, skipped_files,
                    message, started_at, finished_at
             FROM backup_runs ORDER BY started_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(BackupRunRecord {
                    id: r.get(0)?,
                    target_id: r.get(1)?,
                    target_name: r.get(2)?,
                    kind: r.get(3)?,
                    snapshot_id: r.get(4)?,
                    status: r.get(5)?,
                    include_indexes: r.get::<_, i64>(6)? != 0,
                    total_files: r.get(7)?,
                    transferred_files: r.get(8)?,
                    transferred_bytes: r.get(9)?,
                    skipped_files: r.get(10)?,
                    message: r.get(11)?,
                    started_at: r.get(12)?,
                    finished_at: r.get(13)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Update a restored photo's favorite flag directly.
    pub fn set_photo_favorite_single(&self, photo_id: i64, favorite: bool) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET is_favorite = ?1 WHERE id = ?2",
            params![favorite as i64, photo_id],
        )?;
        Ok(())
    }

    /// Find person by exact name (case-sensitive) or create a new named person during restore.
    pub fn find_or_create_named_person(&self, name: &str) -> Result<i64> {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            let conn = self.read_conn();
            let existing: Option<i64> = conn
                .query_row(
                    "SELECT id FROM people WHERE name = ?1 LIMIT 1",
                    params![trimmed],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(id);
            }
        }
        self.create_person(if trimmed.is_empty() { None } else { Some(trimmed) })
    }

    // ---- Cross-Platform Mobile/Web Zero-Retransmission Sync & Reconcile Helpers ----

    pub fn find_photo_id_by_cloud_id(&self, cloud_id: &str) -> Result<Option<i64>> {
        let conn = self.read_conn();
        Ok(conn
            .query_row(
                "SELECT id FROM photos WHERE cloud_asset_id = ?1 AND is_deleted = 0 LIMIT 1",
                params![cloud_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn find_photo_id_by_quick_hash(
        &self,
        quick_hash: &str,
        file_size: Option<i64>,
    ) -> Result<Option<i64>> {
        let conn = self.read_conn();
        if let Some(sz) = file_size.filter(|&s| s > 0) {
            Ok(conn
                .query_row(
                    "SELECT id FROM photos WHERE quick_hash = ?1 AND file_size = ?2 AND is_deleted = 0 LIMIT 1",
                    params![quick_hash, sz],
                    |r| r.get(0),
                )
                .optional()?)
        } else {
            Ok(conn
                .query_row(
                    "SELECT id FROM photos WHERE quick_hash = ?1 AND is_deleted = 0 LIMIT 1",
                    params![quick_hash],
                    |r| r.get(0),
                )
                .optional()?)
        }
    }

    pub fn find_sync_candidates_by_size(&self, file_size: i64) -> Result<Vec<SyncPhotoCandidate>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, filename, file_size, taken_at, width, height, duration_ms, media_type, quick_hash, cloud_asset_id
             FROM photos WHERE is_deleted = 0 AND file_size = ?1 LIMIT 32",
        )?;
        let rows = stmt
            .query_map(params![file_size], |r| {
                Ok(SyncPhotoCandidate {
                    id: r.get(0)?,
                    filename: r.get(1)?,
                    file_size: r.get(2)?,
                    taken_at: r.get(3)?,
                    width: r.get(4)?,
                    height: r.get(5)?,
                    duration_ms: r.get(6)?,
                    media_type: r.get(7)?,
                    quick_hash: r.get(8)?,
                    cloud_asset_id: r.get(9)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn find_sync_candidates_by_taken_window(
        &self,
        taken_at_ms: i64,
        window_ms: i64,
    ) -> Result<Vec<SyncPhotoCandidate>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, filename, file_size, taken_at, width, height, duration_ms, media_type, quick_hash, cloud_asset_id
             FROM photos WHERE is_deleted = 0 AND taken_at BETWEEN ?1 AND ?2 LIMIT 32",
        )?;
        let rows = stmt
            .query_map(params![taken_at_ms - window_ms, taken_at_ms + window_ms], |r| {
                Ok(SyncPhotoCandidate {
                    id: r.get(0)?,
                    filename: r.get(1)?,
                    file_size: r.get(2)?,
                    taken_at: r.get(3)?,
                    width: r.get(4)?,
                    height: r.get(5)?,
                    duration_ms: r.get(6)?,
                    media_type: r.get(7)?,
                    quick_hash: r.get(8)?,
                    cloud_asset_id: r.get(9)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn backfill_cloud_asset_id(&self, photo_id: i64, cloud_id: &str) -> Result<()> {
        let trimmed = cloud_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET cloud_asset_id = ?1 WHERE id = ?2 AND (cloud_asset_id IS NULL OR cloud_asset_id = '')",
            params![trimmed, photo_id],
        )?;
        Ok(())
    }

    pub fn set_photo_quick_hash(&self, photo_id: i64, quick_hash: &str) -> Result<()> {
        let conn = self.writer.lock();
        conn.execute(
            "UPDATE photos SET quick_hash = ?1 WHERE id = ?2",
            params![quick_hash, photo_id],
        )?;
        Ok(())
    }

    pub fn list_photos_missing_quick_hash(&self, limit: usize) -> Result<Vec<(i64, String)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT id, orig_path FROM photos WHERE is_deleted = 0 AND (quick_hash IS NULL OR quick_hash = '') LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_all_cloud_asset_ids(&self) -> Result<Vec<(String, i64)>> {
        let conn = self.read_conn();
        let mut stmt = conn.prepare(
            "SELECT cloud_asset_id, id FROM photos WHERE is_deleted = 0 AND cloud_asset_id IS NOT NULL AND cloud_asset_id != ''",
        )?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_sync_summary(&self) -> Result<(i64, Option<i64>, i64)> {
        let conn = self.read_conn();
        let row = conn.query_row(
            "SELECT
                COUNT(*),
                MAX(taken_at),
                COUNT(CASE WHEN cloud_asset_id IS NOT NULL AND cloud_asset_id != '' THEN 1 END)
             FROM photos WHERE is_deleted = 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        Ok(row)
    }

    pub fn restore_search_history_entry(&self, query: &str, used_at: i64, hits: i64) -> Result<()> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(());
        }
        let conn = self.writer.lock();
        conn.execute(
            "INSERT INTO search_history (query, used_at, hits) VALUES (?1, ?2, ?3)
             ON CONFLICT(query) DO UPDATE SET used_at = MAX(used_at, excluded.used_at), hits = MAX(hits, excluded.hits)",
            params![q, used_at, hits],
        )?;
        Ok(())
    }
}
