use super::*;
use crate::auraeq::eq::{EqMode, FilterType, ParametricFilter};
use rusqlite::params;

fn sample_track(track_key: &str, title: &str, artist: &str) -> TrackRecord {
    TrackRecord {
        track_key: track_key.to_string(),
        title: title.to_string(),
        artist: artist.to_string(),
        adaptive_gains_db: [1.0, -0.5, 0.25, 0.0, 1.5, -1.0, 0.5, 0.75, -0.25, 2.0],
        user_offsets_db: [0.5, 0.0, -1.0, 1.2, 0.0, 0.0, -0.5, 0.8, 1.0, -0.3],
        crest_factor_db: 11.4,
        updated_at: 1_735_579_200,
    }
}

#[test]
fn test_default_prefs_select_jbl_520bt_and_smart_mode() {
    let store = AuraStore::open_in_memory().expect("open in-memory store");
    let prefs = store.get_prefs().expect("get default prefs");
    assert_eq!(prefs.active_headphone_id, "jbl-tune-520bt");
    assert_eq!(prefs.eq_mode, EqMode::Smart);

    let updated = AppPrefs {
        active_headphone_id: "flat".to_string(),
        eq_mode: EqMode::Manual,
        sound_profile: crate::auraeq::dsp::SoundProfile::Balanced,
    };
    store.set_prefs(&updated).expect("set prefs");
    let fetched = store.get_prefs().expect("get updated prefs");
    assert_eq!(fetched, updated);
}

#[test]
fn test_track_roundtrip_and_sql_injection_safety() {
    let store = AuraStore::open_in_memory().expect("open in-memory store");
    let payload = "' ; DROP TABLE tracks; --";
    let rec = sample_track(
        "track:sql-inj' ; DROP TABLE tracks; --",
        &format!("Title {payload}"),
        &format!("Artist {payload}"),
    );

    store.upsert_track(&rec).expect("upsert track");

    let fetched = store
        .get_track(&rec.track_key)
        .expect("get track")
        .expect("track should exist");
    assert_eq!(fetched, rec);

    // Table must remain intact and support further operations.
    let second = sample_track("track:safe-2", "Second Song", "Second Artist");
    store.upsert_track(&second).expect("upsert second track");
    assert_eq!(
        store.get_track("track:safe-2").expect("get second"),
        Some(second)
    );

    // Upsert existing key updates the record in place.
    let mut updated = rec.clone();
    updated.title = "Updated Title".to_string();
    updated.updated_at += 60;
    store.upsert_track(&updated).expect("update track");
    assert_eq!(
        store.get_track(&rec.track_key).expect("get updated"),
        Some(updated)
    );
}

#[test]
fn test_custom_headphone_persistence() {
    let store = AuraStore::open_in_memory().expect("open in-memory store");
    assert!(store
        .list_custom_headphones()
        .expect("list empty")
        .is_empty());

    let profile_v1 = HeadphoneProfile {
        id: "custom-hd600".to_string(),
        name: "Sennheiser HD 600".to_string(),
        source: "User Import".to_string(),
        target: "Harman 2018".to_string(),
        filters: vec![ParametricFilter {
            enabled: true,
            filter_type: FilterType::LowShelf,
            freq_hz: 90.0,
            gain_db: 3.5,
            q: 0.71,
        }],
    };
    store
        .save_custom_headphone(&profile_v1)
        .expect("save custom headphone");

    let list1 = store.list_custom_headphones().expect("list v1");
    assert_eq!(list1, vec![profile_v1.clone()]);

    let profile_v2 = HeadphoneProfile {
        id: "custom-hd600".to_string(),
        name: "Sennheiser HD 600 (Rev 2)".to_string(),
        source: "User Import".to_string(),
        target: "Diffuse Field".to_string(),
        filters: vec![ParametricFilter {
            enabled: true,
            filter_type: FilterType::Peak,
            freq_hz: 3000.0,
            gain_db: -1.5,
            q: 1.8,
        }],
    };
    store
        .save_custom_headphone(&profile_v2)
        .expect("overwrite custom headphone");

    let list2 = store.list_custom_headphones().expect("list v2");
    assert_eq!(list2, vec![profile_v2]);
}

#[test]
fn test_corrupted_json_blob_in_db_falls_back_cleanly() {
    let store = AuraStore::open_in_memory().expect("open in-memory store");
    let rec = sample_track("track:corrupt-1", "Corrupt Track", "Test Artist");
    store.upsert_track(&rec).expect("upsert track");

    store
        .conn
        .execute(
            "UPDATE tracks SET adaptive_gains_json = ?1 WHERE track_key = ?2",
            params!["{not-valid-json", rec.track_key],
        )
        .expect("corrupt adaptive_gains_json directly");

    let fetched = store
        .get_track(&rec.track_key)
        .expect("get_track must not fail on corrupted JSON")
        .expect("track row must still be returned");

    assert_eq!(fetched.track_key, rec.track_key);
    assert_eq!(fetched.title, rec.title);
    assert_eq!(fetched.artist, rec.artist);
    assert_eq!(fetched.adaptive_gains_db, [0.0; 10]);
    assert_eq!(fetched.user_offsets_db, rec.user_offsets_db);
}

#[test]
fn test_sqlite_memory_pragmas_applied() {
    let mem_store = AuraStore::open_in_memory().expect("open in-memory store");
    let cache_size: i64 = mem_store
        .conn
        .query_row("PRAGMA cache_size;", [], |row| row.get(0))
        .expect("query cache_size");
    let mmap_size: Option<i64> = mem_store
        .conn
        .query_row("PRAGMA mmap_size;", [], |row| row.get(0))
        .optional()
        .expect("query mmap_size");
    assert_eq!(cache_size, -1024);
    assert_eq!(mmap_size.unwrap_or(0), 0);

    let dir = tempfile::tempdir().expect("create tempdir");
    let db_path = dir.path().join("auraeq.db");
    let file_store = AuraStore::open(&db_path).expect("open file store");

    let journal_mode: String = file_store
        .conn
        .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
        .expect("query journal_mode");
    let file_cache_size: i64 = file_store
        .conn
        .query_row("PRAGMA cache_size;", [], |row| row.get(0))
        .expect("query file cache_size");
    let file_mmap_size: i64 = file_store
        .conn
        .query_row("PRAGMA mmap_size;", [], |row| row.get(0))
        .expect("query file mmap_size");

    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    assert_eq!(file_cache_size, -1024);
    assert_eq!(file_mmap_size, 0);
}

#[test]
fn test_delete_track_removes_record() {
    let store = AuraStore::open_in_memory().expect("open in-memory store");
    let rec = sample_track("track:to-delete", "Delete Me", "Artist");
    store.upsert_track(&rec).expect("upsert track");

    assert!(store
        .get_track(&rec.track_key)
        .expect("get before delete")
        .is_some());

    store.delete_track(&rec.track_key).expect("delete track");
    assert_eq!(store.get_track(&rec.track_key).expect("get after delete"), None);

    // Deleting a non-existent key is idempotent.
    store
        .delete_track("track:does-not-exist")
        .expect("delete missing track");
}

#[test]
fn test_schema_v1_to_v2_invalidates_auto_only_cached_tracks_and_keeps_user_offsets() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let db_path = dir.path().join("auraeq.db");

    // Simulate a legacy v1 database with one auto-only row and one customized row.
    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw v1 db");
        conn.execute_batch(
            "CREATE TABLE tracks (
                 track_key TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 artist TEXT NOT NULL,
                 adaptive_gains_json TEXT NOT NULL,
                 user_offsets_json TEXT NOT NULL,
                 crest_factor_db REAL NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE prefs (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 active_headphone_id TEXT NOT NULL,
                 eq_mode TEXT NOT NULL
             );
             CREATE TABLE custom_headphones (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 source TEXT NOT NULL,
                 target TEXT NOT NULL,
                 filters_json TEXT NOT NULL
             );",
        )
        .expect("create v1 schema");

        conn.execute(
            "INSERT INTO tracks (track_key, title, artist, adaptive_gains_json, user_offsets_json, crest_factor_db, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                "izel::gurur",
                "Gurur",
                "İzel",
                "[0.6,-3.5,-3.2,-3.2,-3.5,-3.1,2.6,3.5,3.5,3.5]",
                "[0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0]",
                9.9,
                1000
            ],
        )
        .expect("insert auto-only track");

        conn.execute(
            "INSERT INTO tracks (track_key, title, artist, adaptive_gains_json, user_offsets_json, crest_factor_db, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                "gulsen::ruhumu asla",
                "Ruhumu Asla",
                "Gülşen",
                "[0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0]",
                "[1.5,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0,0.0]",
                8.5,
                1001
            ],
        )
        .expect("insert user-offset track");
    }

    let store = AuraStore::open(&db_path).expect("reopen with v2 migration");
    assert_eq!(store.get_track("izel::gurur").expect("query auto"), None);

    let preserved = store
        .get_track("gulsen::ruhumu asla")
        .expect("query custom")
        .expect("user-offset track should be preserved");
    assert_eq!(preserved.user_offsets_db[0], 1.5);

    let version: i64 = store
        .conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .expect("query user_version");
    assert_eq!(version, 3);
}

#[test]
fn test_prefs_sound_profile_persistence_and_v2_to_v3_migration() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let db_path = dir.path().join("auraeq.db");

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open v2 db");
        conn.execute_batch(
            "CREATE TABLE tracks (
                 track_key TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 artist TEXT NOT NULL,
                 adaptive_gains_json TEXT NOT NULL,
                 user_offsets_json TEXT NOT NULL,
                 crest_factor_db REAL NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE prefs (
                 id INTEGER PRIMARY KEY CHECK (id = 1),
                 active_headphone_id TEXT NOT NULL,
                 eq_mode TEXT NOT NULL
             );
             CREATE TABLE custom_headphones (
                 id TEXT PRIMARY KEY,
                 name TEXT NOT NULL,
                 source TEXT NOT NULL,
                 target TEXT NOT NULL,
                 filters_json TEXT NOT NULL
             );
             INSERT INTO prefs (id, active_headphone_id, eq_mode)
             VALUES (1, 'jbl-tune-520bt', '\"smart\"');
             PRAGMA user_version = 2;",
        )
        .expect("seed v2 db");
    }

    let store = AuraStore::open(&db_path).expect("open migrated v3 db");
    let initial = store.get_prefs().expect("get migrated prefs");
    assert_eq!(initial.sound_profile, crate::auraeq::dsp::SoundProfile::Balanced);

    let updated = AppPrefs {
        active_headphone_id: "jbl-tune-520bt".to_string(),
        eq_mode: EqMode::Smart,
        sound_profile: crate::auraeq::dsp::SoundProfile::Warm,
    };
    store.set_prefs(&updated).expect("save warm profile");
    assert_eq!(store.get_prefs().expect("reload prefs"), updated);

    let version: i64 = store
        .conn
        .query_row("PRAGMA user_version;", [], |row| row.get(0))
        .expect("query user_version");
    assert_eq!(version, 3);
}
