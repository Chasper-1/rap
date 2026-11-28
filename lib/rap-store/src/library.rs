//! Индексация библиотеки: рекурсивный обход папок, чтение метаданных
//! через rap-engine и запись в таблицу `tracks`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, bail};
use rap_core::scanner;
use rap_engine::probe_metadata;
use rusqlite::Connection;

use crate::core::{self, TrackRow};

// Обходит `root` рекурсивно и обновляет записи обо всех найденных
// аудиофайлах. Возвращает количество проиндексированных файлов.
pub fn index_dir(conn: &Connection, root: &Path) -> anyhow::Result<usize> {
    if !root.is_dir() {
        bail!("не папка: {}", root.display());
    }

    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = scanner::scan_dir(&dir)
            .with_context(|| format!("не удалось прочитать папку {}", dir.display()))?;
        for entry in entries {
            if entry.is_dir {
                stack.push(entry.path);
            } else {
                index_file(conn, &entry.path)?;
                count += 1;
            }
        }
    }
    Ok(count)
}

// Метаданные одного файла → строка БД. Даже если формат не распознан,
// файл остаётся в библиотеке (с пустыми полями): битый трек не должен
// срывать индексацию остальной папки. Причина ошибки теряется здесь
// намеренно — в БД нет поля для неё, а обход должен быть устойчивым.
fn index_file(conn: &Connection, path: &Path) -> anyhow::Result<()> {
    let meta = probe_metadata(path).unwrap_or_default();
    let mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);

    let track = TrackRow {
        path: path.to_string_lossy().into_owned(),
        duration: meta.duration.map(|d| d.as_secs_f64()),
        codec: meta.codec,
        sample_rate: meta.sample_rate,
        channels: meta.channels,
        bitrate: meta.bitrate,
        artist: meta.artist,
        album: meta.album,
        title: meta.title,
        mtime,
    };
    core::upsert_track(conn, &track).with_context(|| format!("не удалось записать {}", track.path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::path::PathBuf;

    fn write_wav(path: &Path, sample_rate: u32, seconds: u32) {
        let data_len = sample_rate * seconds * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);
        File::create(path).unwrap().write_all(&wav).unwrap();
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("rap_library_tests")
            .join(format!("{name}_{}", std::process::id()));
        if dir.exists() {
            std::fs::remove_dir_all(&dir).expect("тестовая папка не удалилась");
        }
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        dir
    }

    fn test_conn(name: &str) -> Connection {
        let dir = std::env::temp_dir().join(format!("rap_library_db_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.db"));
        if path.exists() {
            std::fs::remove_file(&path).expect("тестовая БД не удалилась");
        }
        core::open(&path).unwrap()
    }

    #[test]
    fn indexes_nested_audio_with_metadata() {
        let dir = test_dir("nested");
        write_wav(&dir.join("sub").join("song.wav"), 44100, 1);
        std::fs::write(dir.join("note.txt"), b"ignore").unwrap();

        let conn = test_conn("nested");
        assert_eq!(index_dir(&conn, &dir).unwrap(), 1);
        let tracks = core::list_tracks(&conn).unwrap();
        assert_eq!(tracks.len(), 1);
        assert!(tracks[0].path.ends_with("song.wav"));
        assert_eq!(tracks[0].sample_rate, Some(44100));
        assert_eq!(tracks[0].channels, Some(1));
        assert!(tracks[0].duration.is_some_and(|d| (d - 1.0).abs() < 0.05));

        // Повторная индексация не создаёт дубликатов.
        assert_eq!(index_dir(&conn, &dir).unwrap(), 1);
        assert_eq!(core::list_tracks(&conn).unwrap().len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_dir_is_error() {
        let dir = test_dir("missing").join("нет");
        assert!(index_dir(&test_conn("missing"), &dir).is_err());
    }

    // Неразобранный файл не теряется: остаётся в библиотеке с пустыми
    // полями метаданных, но с реальным временем изменения.
    #[test]
    fn indexes_unreadable_audio_with_empty_metadata() {
        let dir = test_dir("garbage");
        let file = dir.join("broken.mp3");
        std::fs::write(&file, b"not an mp3").unwrap();

        let conn = test_conn("garbage");
        assert_eq!(index_dir(&conn, &dir).unwrap(), 1);
        let tracks = core::list_tracks(&conn).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].path, file.to_string_lossy());
        assert_eq!(tracks[0].codec, None);
        assert_eq!(tracks[0].duration, None);
        assert_eq!(tracks[0].sample_rate, None);
        assert_eq!(tracks[0].artist, None);
        assert!(tracks[0].mtime.is_some());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
