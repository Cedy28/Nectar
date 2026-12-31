//! SQLite persistence layer for tracks, preferences, and headphone profiles.

use crate::auraeq::autoeq::HeadphoneProfile;
use crate::auraeq::dsp::SoundProfile;
use crate::auraeq::eq::{EqMode, ParametricFilter};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

const DEFAULT_HEADPHONE_ID: &str = "jbl-tune-520bt";

#[derive(thiserror::Error, Debug)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackRecord {
    pub track_key: String,
    pub title: String,
    pub artist: String,
    pub adaptive_gains_db: [f64; 10],
    pub user_offsets_db: [f64; 10],
    pub crest_factor_db: f64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppPrefs {
    pub active_headphone_id: String,
    pub eq_mode: EqMode,
    #[serde(default)]
    pub sound_profile: SoundProfile,
}

impl Default for AppPrefs {
    fn default() -> Self {
        Self {
            active_headphone_id: DEFAULT_HEADPHONE_ID.to_string(),
            eq_mode: EqMode::Smart,
            sound_profile: SoundProfile::Balanced,
        }
    }
}

pub struct AuraStore {
    conn: Connection,
}

impl AuraStore {
    /// Opens (or creates) an on-disk SQLite database at `db_path` with AuraEQ memory caps and schema.
    pub fn open(db_path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(db_path)?;
        Self::init(conn)
    }

    /// Opens an isolated in-memory SQLite database for testing.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA cache_size = -1024;
             PRAGMA mmap_size = 0;

             CREATE TABLE IF NOT EXISTS tracks (
                 track_key TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 artist TEXT NOT NULL,
                 adaptive_gains_json TEXT NOT NULL,
                 user_offsets_json TEXT NOT NULL,
                 crest_factor_db REAL NOT NULL,
                 updated_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS prefs (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 active_headphone_id TEXT NOT NULL,
                 eq_mode TEXT NOT NULL,
                 sound_profile TEXT NOT NULL DEFAULT '\"balanced\"'
             );

             CREATE TABLE IF NOT EXISTS custom_headphones (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 source TEXT NOT NULL,
                 target TEXT NOT NULL,
                 filters_json TEXT NOT NULL
             );",
        )?;

        let user_version: i64 = conn.query_row("PRAGMA user_version;", [], |row| row.get(0))?;
        if user_version < 2 {
            // Invalidate legacy v1 pure-pink-noise adaptive cache rows while preserving any row
            // with non-zero user manual offsets.
            let mut stmt = conn.prepare("SELECT track_key, user_offsets_json FROM tracks")?;
            let keys_to_delete: Vec<String> = stmt
                .query_map([], |row| {
                    let key: String = row.get(0)?;
                    let offsets_json: String = row.get(1)?;
                    Ok((key, offsets_json))
                })?
                .filter_map(|res| res.ok())
                .filter(|(_, json)| decode_band_gains(json).iter().all(|g| g.abs() < 1e-9))
                .map(|(key, _)| key)
                .collect();
            drop(stmt);

            for key in keys_to_delete {
                conn.execute("DELETE FROM tracks WHERE track_key = ?1", params![key])?;
            }
            conn.execute_batch("PRAGMA user_version = 2;")?;
        }
        if user_version < 3 {
            // Add `sound_profile` column cleanly when upgrading from v1/v2 databases.
            let has_col: bool = {
                let mut stmt = conn.prepare("PRAGMA table_info(prefs);")?;
                let cols: Vec<String> = stmt
                    .query_map([], |row| row.get::<_, String>(1))?
                    .filter_map(|r| r.ok())
                    .collect();
                cols.iter().any(|c| c == "sound_profile")
            };
            if !has_col {
                conn.execute_batch(
                    "ALTER TABLE prefs ADD COLUMN sound_profile TEXT NOT NULL DEFAULT '\"balanced\"';",
                )?;
            }
            conn.execute_batch("PRAGMA user_version = 3;")?;
        }

        Ok(Self { conn })
    }

    /// Retrieves a stored track EQ record by its canonical key, falling back to zeroed gains if JSON is corrupted.
    pub fn get_track(&self, track_key: &str) -> Result<Option<TrackRecord>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT track_key, title, artist, adaptive_gains_json, user_offsets_json, crest_factor_db, updated_at
                 FROM tracks
                 WHERE track_key = ?1",
                params![track_key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, f64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .optional()?;

        Ok(row.map(
            |(key, title, artist, adaptive_json, user_json, crest_factor_db, updated_at)| {
                TrackRecord {
                    track_key: key,
                    title,
                    artist,
                    adaptive_gains_db: decode_band_gains(&adaptive_json),
                    user_offsets_db: decode_band_gains(&user_json),
                    crest_factor_db: if crest_factor_db.is_finite() {
                        crest_factor_db
                    } else {
                        0.0
                    },
                    updated_at,
                }
            },
        ))
    }

    /// Inserts or updates a track EQ record using parameterized SQL.
    pub fn upsert_track(&self, rec: &TrackRecord) -> Result<(), StoreError> {
        let adaptive_json = serde_json::to_string(&rec.adaptive_gains_db)?;
        let user_json = serde_json::to_string(&rec.user_offsets_db)?;
        self.conn.execute(
            "INSERT INTO tracks (
                 track_key, title, artist, adaptive_gains_json, user_offsets_json, crest_factor_db, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(track_key) DO UPDATE SET
                 title = excluded.title,
                 artist = excluded.artist,
                 adaptive_gains_json = excluded.adaptive_gains_json,
                 user_offsets_json = excluded.user_offsets_json,
                 crest_factor_db = excluded.crest_factor_db,
                 updated_at = excluded.updated_at",
            params![
                rec.track_key,
                rec.title,
                rec.artist,
                adaptive_json,
                user_json,
                rec.crest_factor_db,
                rec.updated_at
            ],
        )?;
        Ok(())
    }

    /// Deletes a track EQ record by key.
    pub fn delete_track(&self, track_key: &str) -> Result<(), StoreError> {
        self.conn.execute(
            "DELETE FROM tracks WHERE track_key = ?1",
            params![track_key],
        )?;
        Ok(())
    }

    /// Returns persisted application preferences, falling back to `AppPrefs::default()` when unset or corrupted.
    pub fn get_prefs(&self) -> Result<AppPrefs, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT active_headphone_id, eq_mode, sound_profile FROM prefs WHERE id = 1",
                params![],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;

        match row {
            None => Ok(AppPrefs::default()),
            Some((headphone_id, eq_mode_json, sound_profile_json)) => {
                let active_headphone_id = if headphone_id.trim().is_empty() {
                    DEFAULT_HEADPHONE_ID.to_string()
                } else {
                    headphone_id
                };
                let eq_mode = serde_json::from_str::<EqMode>(&eq_mode_json).unwrap_or(EqMode::Smart);
                let sound_profile = serde_json::from_str::<SoundProfile>(&sound_profile_json)
                    .unwrap_or(SoundProfile::Balanced);
                Ok(AppPrefs {
                    active_headphone_id,
                    eq_mode,
                    sound_profile,
                })
            }
        }
    }

    /// Persists application preferences.
    pub fn set_prefs(&self, prefs: &AppPrefs) -> Result<(), StoreError> {
        let eq_mode_json = serde_json::to_string(&prefs.eq_mode)?;
        let sound_profile_json = serde_json::to_string(&prefs.sound_profile)?;
        self.conn.execute(
            "INSERT INTO prefs (id, active_headphone_id, eq_mode, sound_profile)
             VALUES (1, ?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET
                 active_headphone_id = excluded.active_headphone_id,
                 eq_mode = excluded.eq_mode,
                 sound_profile = excluded.sound_profile",
            params![prefs.active_headphone_id, eq_mode_json, sound_profile_json],
        )?;
        Ok(())
    }

    /// Inserts or updates a user-imported custom headphone profile.
    pub fn save_custom_headphone(&self, profile: &HeadphoneProfile) -> Result<(), StoreError> {
        let filters_json = serde_json::to_string(&profile.filters)?;
        self.conn.execute(
            "INSERT INTO custom_headphones (id, name, source, target, filters_json)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
                 name = excluded.name,
                 source = excluded.source,
                 target = excluded.target,
                 filters_json = excluded.filters_json",
            params![
                profile.id,
                profile.name,
                profile.source,
                profile.target,
                filters_json
            ],
        )?;
        Ok(())
    }

    /// Lists all custom headphone profiles ordered by name, falling back to empty filters on corrupted JSON.
    pub fn list_custom_headphones(&self) -> Result<Vec<HeadphoneProfile>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, source, target, filters_json
             FROM custom_headphones
             ORDER BY name ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;

        let mut profiles = Vec::new();
        for row in rows {
            let (id, name, source, target, filters_json) = row?;
            let filters =
                serde_json::from_str::<Vec<ParametricFilter>>(&filters_json).unwrap_or_default();
            profiles.push(HeadphoneProfile {
                id,
                name,
                source,
                target,
                filters,
            });
        }
        Ok(profiles)
    }
}

fn decode_band_gains(raw: &str) -> [f64; 10] {
    match serde_json::from_str::<[f64; 10]>(raw) {
        Ok(mut gains) => {
            for g in &mut gains {
                if !g.is_finite() {
                    *g = 0.0;
                }
            }
            gains
        }
        Err(_) => [0.0; 10],
    }
}

#[cfg(test)]
mod tests;
