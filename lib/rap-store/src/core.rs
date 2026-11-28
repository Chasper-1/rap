//! Синхронный слой над SQLite: схема и базовые операции.
//! Вызывается только из потока-воркера `Store` (см. lib.rs), поэтому
//! мутексы не нужны — соединение всегда принадлежит одному потоку.

use rusqlite::{Connection, Row, named_params};
use std::path::Path;

// Создаёт схему БД, если её ещё нет.
pub fn init(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS settings (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS tracks (
             path        TEXT PRIMARY KEY,
             duration    REAL,
             codec       TEXT,
             sample_rate INTEGER,
             channels    INTEGER,
             bitrate     INTEGER,
             artist      TEXT,
             album       TEXT,
             title       TEXT,
             mtime       INTEGER
         );",
    )
}

// Строка таблицы библиотеки.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackRow {
    pub path: String,
    pub duration: Option<f64>,
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub bitrate: Option<u32>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
    pub mtime: Option<i64>,
}

fn track_from_row(row: &Row<'_>) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        path: row.get(0)?,
        duration: row.get(1)?,
        codec: row.get(2)?,
        sample_rate: row
            .get::<_, Option<i64>>(3)?
            .and_then(|v| u32::try_from(v).ok()),
        channels: row
            .get::<_, Option<i64>>(4)?
            .and_then(|v| u16::try_from(v).ok()),
        bitrate: row
            .get::<_, Option<i64>>(5)?
            .and_then(|v| u32::try_from(v).ok()),
        artist: row.get(6)?,
        album: row.get(7)?,
        title: row.get(8)?,
        mtime: row.get(9)?,
    })
}

// Добавляет или обновляет трек по пути.
pub fn upsert_track(conn: &Connection, track: &TrackRow) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO tracks
             (path, duration, codec, sample_rate, channels, bitrate,
              artist, album, title, mtime)
         VALUES
             (:path, :duration, :codec, :sample_rate, :channels, :bitrate,
              :artist, :album, :title, :mtime)
         ON CONFLICT(path) DO UPDATE SET
             duration = excluded.duration,
             codec = excluded.codec,
             sample_rate = excluded.sample_rate,
             channels = excluded.channels,
             bitrate = excluded.bitrate,
             artist = excluded.artist,
             album = excluded.album,
             title = excluded.title,
             mtime = excluded.mtime",
        named_params! {
            ":path": &track.path,
            ":duration": &track.duration,
            ":codec": &track.codec,
            ":sample_rate": &track.sample_rate.map(i64::from),
            ":channels": &track.channels.map(i64::from),
            ":bitrate": &track.bitrate.map(i64::from),
            ":artist": &track.artist,
            ":album": &track.album,
            ":title": &track.title,
            ":mtime": &track.mtime,
        },
    )?;
    Ok(())
}

// Находит трек по пути.
pub fn get_track(conn: &Connection, path: &str) -> rusqlite::Result<Option<TrackRow>> {
    let mut stmt = conn.prepare(
        "SELECT path, duration, codec, sample_rate, channels, bitrate,
                artist, album, title, mtime
         FROM tracks WHERE path = ?1",
    )?;
    let mut rows = stmt.query([path])?;
    match rows.next()? {
        Some(row) => Ok(Some(track_from_row(row)?)),
        None => Ok(None),
    }
}

// Все треки библиотеки (в алфавитном порядке путей).
pub fn list_tracks(conn: &Connection) -> rusqlite::Result<Vec<TrackRow>> {
    let mut stmt = conn.prepare(
        "SELECT path, duration, codec, sample_rate, channels, bitrate,
                artist, album, title, mtime
         FROM tracks ORDER BY path",
    )?;
    let rows = stmt.query_map([], track_from_row)?;
    rows.collect()
}

// Читает значение настройки по ключу.
pub fn get(conn: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    match rows.next()? {
        Some(row) => Ok(Some(row.get(0)?)),
        None => Ok(None),
    }
}

// Записывает значение настройки (upsert по ключу).
pub fn set(conn: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

// Открывает соединение с БД и инициализирует схему.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    init(&mut conn)?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_conn(name: &str) -> Connection {
        let dir = std::env::temp_dir().join(format!("rap_store_core_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("тестовая папка не создалась");
        let path = dir.join(format!("{name}.db"));
        if path.exists() {
            std::fs::remove_file(&path).expect("тестовый файл не удалился");
        }
        open(&path).expect("открытие БД")
    }

    #[test]
    fn init_idempotent() {
        let mut conn = test_conn("init_idempotent");
        init(&mut conn).expect("повторный init не должен падать");
    }

    #[test]
    fn set_get_roundtrip() {
        let conn = test_conn("set_get_roundtrip");
        set(&conn, "volume", "0.7").unwrap();
        assert_eq!(get(&conn, "volume").unwrap(), Some("0.7".to_string()));
    }

    #[test]
    fn get_missing_is_none() {
        let conn = test_conn("get_missing_is_none");
        assert_eq!(get(&conn, "nope").unwrap(), None);
    }

    #[test]
    fn set_overwrites() {
        let conn = test_conn("set_overwrites");
        set(&conn, "lang", "ru").unwrap();
        set(&conn, "lang", "en").unwrap();
        assert_eq!(get(&conn, "lang").unwrap(), Some("en".to_string()));
    }

    #[test]
    fn track_upsert_and_list() {
        let conn = test_conn("tracks");
        let track = TrackRow {
            path: "/music/song.mp3".into(),
            duration: Some(203.5),
            codec: Some("mp3".into()),
            sample_rate: Some(44100),
            channels: Some(2),
            bitrate: Some(320000),
            artist: Some("Автор".into()),
            album: Some("Альбом".into()),
            title: Some("Песня".into()),
            mtime: Some(123456),
        };
        upsert_track(&conn, &track).unwrap();
        assert_eq!(get_track(&conn, &track.path).unwrap(), Some(track.clone()));

        let updated = TrackRow {
            title: Some("Новое имя".into()),
            ..track.clone()
        };
        upsert_track(&conn, &updated).unwrap();
        assert_eq!(list_tracks(&conn).unwrap(), vec![updated]);
    }

    #[test]
    fn track_missing_is_none_and_null_fields_roundtrip() {
        let conn = test_conn("track_nulls");
        assert_eq!(get_track(&conn, "/music/ghost.mp3").unwrap(), None);

        let track = TrackRow {
            path: "/music/unknown.mp3".into(),
            ..Default::default()
        };
        upsert_track(&conn, &track).unwrap();
        assert_eq!(get_track(&conn, &track.path).unwrap(), Some(track));
    }

    #[test]
    fn list_tracks_is_sorted_by_path() {
        let conn = test_conn("track_order");
        for path in ["/music/z.mp3", "/music/a.mp3", "/music/m.mp3"] {
            upsert_track(
                &conn,
                &TrackRow {
                    path: path.into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let paths: Vec<_> = list_tracks(&conn)
            .unwrap()
            .into_iter()
            .map(|t| t.path)
            .collect();
        assert_eq!(paths, ["/music/a.mp3", "/music/m.mp3", "/music/z.mp3"]);
    }

    #[test]
    fn open_creates_schema_in_new_file() {
        let dir = std::env::temp_dir().join(format!("rap_store_open_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fresh.db");
        if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        let conn = open(&path).expect("новая БД должна создаться со схемой");
        let tables: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' \
                 AND name IN ('settings', 'tracks')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 2);
        drop(conn);
        std::fs::remove_file(&path).unwrap();
    }
}
