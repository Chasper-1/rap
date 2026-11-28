use anyhow::{Context, anyhow, bail};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecId, CODEC_ID_NULL_AUDIO, well_known as codecs};
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::StandardTag;

// Кадры и частота → длительность. Битый контейнер может сообщить
// sample_rate = 0: деление даёт inf/NaN, а Duration::from_secs_f64 на них
// паникует (в release с panic = "abort" это роняет весь процесс).
fn duration_from_frames(frames: u64, rate: u32) -> Option<Duration> {
    if rate == 0 {
        return None;
    }
    let secs = frames as f64 / f64::from(rate);
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

// Метаданные аудиофайла: всё, что можно узнать без полного декодирования.
// Отдельные поля остаются `None`, если формат их не сообщает.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackMeta {
    pub duration: Option<Duration>,
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    // Бит/с. Считается из размера файла и длительности, если в контейнере
    // нет явного значения (symphonia его не публикует).
    pub bitrate: Option<u32>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub title: Option<String>,
}

// Читает метаданные файла через symphonia. Ошибка возвращается вместе
// с причиной (открытие, probe, отсутствие аудиодорожки), чтобы вызывающий
// мог показать её, а не гадать, почему метаданные пустые.
pub fn probe_metadata(path: &Path) -> anyhow::Result<TrackMeta> {
    let file = File::open(path).map_err(|e| {
        let reason = match e.kind() {
            io::ErrorKind::NotFound => "файл не найден, проверьте путь",
            io::ErrorKind::PermissionDenied => "нет прав на чтение",
            _ => return anyhow!("{}: {}", path.display(), e),
        };
        anyhow!("{}: {}", path.display(), reason)
    })?;
    let size = file.metadata().ok().map(|m| m.len());
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut reader = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            mss,
            FormatOptions::default(),
            Default::default(),
        )
        .with_context(|| format!("не удалось определить формат {}", path.display()))?;

    // Клонируем параметры и длительность: дальше reader понадобится
    // изменяемо (для чтения тегов).
    let (params, frames, track_duration, track_time_base, format_name) = {
        let track = reader
            .tracks()
            .iter()
            .find(|t| match &t.codec_params {
                Some(CodecParameters::Audio(p)) => p.codec != CODEC_ID_NULL_AUDIO,
                _ => false,
            })
            .ok_or_else(|| anyhow!("в файле {} нет аудиодорожки", path.display()))?;
        let params = match &track.codec_params {
            Some(CodecParameters::Audio(p)) => p.clone(),
            _ => bail!("у аудиодорожки {} нет параметров кодека", path.display()),
        };
        (
            params,
            track.num_frames,
            track.duration,
            track.time_base,
            reader.format_info().short_name.to_string(),
        )
    };

    let duration = frames
        .zip(params.sample_rate)
        .and_then(|(n, rate)| duration_from_frames(n, rate))
        .or_else(|| {
            track_time_base
                .zip(track_duration)
                .and_then(|(base, dur)| base.calc_duration(dur))
                .and_then(|time| {
                    let secs = time.as_secs_f64();
                    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
                })
        });

    let mut meta = TrackMeta {
        duration,
        codec: Some(codec_name(&params.codec, &format_name)),
        sample_rate: params.sample_rate,
        channels: params.channels.as_ref().map(|c| c.count() as u16),
        bitrate: size.zip(duration).and_then(|(bytes, dur)| {
            let secs = dur.as_secs_f64();
            (secs > 0.0).then_some((bytes as f64 * 8.0 / secs) as u32)
        }),
        ..Default::default()
    };

    if let Some(revision) = reader.metadata().current() {
        for tag in &revision.media.tags {
            let (field, value) = match &tag.std {
                Some(StandardTag::Artist(v)) => (&mut meta.artist, v.to_string()),
                Some(StandardTag::Album(v)) => (&mut meta.album, v.to_string()),
                Some(StandardTag::TrackTitle(v)) => (&mut meta.title, v.to_string()),
                _ => {
                    // Не все форматы заполняют стандартные теги: пробуем
                    // сырые ключи (ID3, Vorbis, RIFF INFO).
                    let key = tag.raw.key.to_ascii_lowercase();
                    let value = tag.raw.value.to_string();
                    match key.as_str() {
                        "artist" | "albumartist" | "trackartist" | "iart" => {
                            (&mut meta.artist, value)
                        }
                        "album" | "ipal" => (&mut meta.album, value),
                        "title" | "tracktitle" | "inam" => (&mut meta.title, value),
                        _ => continue,
                    }
                }
            };
            if field.is_none() {
                *field = Some(value);
            }
        }
    }

    // symphonia 0.6 не отдаёт LIST/INFO WAV-файлов через reader.metadata():
    // читаем эти теги напрямую, если стандартные поля остались пустыми.
    if meta.artist.is_none() || meta.album.is_none() || meta.title.is_none() {
        let (artist, album, title) = riff_info_tags(path);
        meta.artist = meta.artist.or(artist);
        meta.album = meta.album.or(album);
        meta.title = meta.title.or(title);
    }

    Ok(meta)
}

// Максимум байт, которые читаем в один тег. Реальные текстовые поля
// короче, а огромное значение из битового файла не должно привести
// к выделению гигабайтов памяти.
const MAX_TAG_BYTES: u64 = 4 * 1024;

// Читает ровно `buf` из позиции `pos`.
fn read_at(file: &mut File, pos: u64, buf: &mut [u8]) -> io::Result<()> {
    file.seek(SeekFrom::Start(pos))?;
    file.read_exact(buf)
}

// Ищет RIFF INFO-чанки IART/IPRD/IPAL/INAM внутри LIST ... INFO.
// Читает файл потоково, прыгая по чанкам: не нужно грузить первые
// 4 МиБ в память и теги после большого data-чанка теперь тоже видны.
fn riff_info_tags(path: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let empty = (None, None, None);
    let Ok(mut file) = File::open(path) else {
        return empty;
    };

    let mut header = [0u8; 12];
    if read_at(&mut file, 0, &mut header).is_err() {
        return empty;
    }
    if &header[..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return empty;
    }

    let mut artist = None;
    let mut album = None;
    let mut title = None;
    let mut set_tag = |id: &[u8], value: String| match id {
        b"IART" if artist.is_none() => artist = Some(value),
        b"IPRD" | b"IPAL" if album.is_none() => album = Some(value),
        b"INAM" if title.is_none() => title = Some(value),
        _ => {}
    };

    let mut chunk = [0u8; 8];
    let mut pos = 12u64; // после RIFF-заголовка и поля "WAVE"
    while let Some(start) = pos.checked_add(8) {
        if read_at(&mut file, pos, &mut chunk).is_err() {
            break;
        }
        let id = chunk[..4].to_vec();
        let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        let Some(end) = start.checked_add(len) else {
            break;
        };

        if id == b"LIST" && len >= 4 {
            let mut list_type = [0u8; 4];
            if read_at(&mut file, start, &mut list_type).is_err() {
                break;
            }
            if &list_type == b"INFO" {
                // Внутри LIST его тип ("INFO"), затем обычные INFO-чанки.
                let mut inner = start + 4;
                while let Some(value_start) = inner.checked_add(8) {
                    if value_start > end || read_at(&mut file, inner, &mut chunk).is_err() {
                        break;
                    }
                    let tag_id = chunk[..4].to_vec();
                    let tag_len =
                        u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
                    let Some(value_end) = value_start.checked_add(tag_len) else {
                        break;
                    };
                    if value_end > end {
                        break;
                    }
                    let mut value = vec![0u8; tag_len.min(MAX_TAG_BYTES) as usize];
                    if read_at(&mut file, value_start, &mut value).is_err() {
                        break;
                    }
                    set_tag(
                        &tag_id,
                        String::from_utf8_lossy(&value)
                            .trim_end_matches('\0')
                            .to_string(),
                    );
                    inner = value_end + tag_len % 2;
                }
            }
        } else if len > 0 {
            // Вне LIST нас интересуют только маленькие текстовые чанки.
            let mut value = vec![0u8; len.min(MAX_TAG_BYTES) as usize];
            if read_at(&mut file, start, &mut value).is_err() {
                break;
            }
            set_tag(
                &id,
                String::from_utf8_lossy(&value)
                    .trim_end_matches('\0')
                    .to_string(),
            );
        }

        let Some(next) = end.checked_add(len % 2) else {
            break;
        };
        if next <= pos {
            break;
        }
        pos = next;
    }

    (artist, album, title)
}

// Имя кодекса по его ID. Для редких кодексов fallback — имя контейнера.
fn codec_name(id: &AudioCodecId, format_name: &str) -> String {
    let known = if *id == codecs::CODEC_ID_MP3 {
        Some("mp3")
    } else if *id == codecs::CODEC_ID_AAC {
        Some("aac")
    } else if *id == codecs::CODEC_ID_FLAC {
        Some("flac")
    } else if *id == codecs::CODEC_ID_OPUS {
        Some("opus")
    } else if *id == codecs::CODEC_ID_VORBIS {
        Some("vorbis")
    } else if *id == codecs::CODEC_ID_PCM_S16LE
        || *id == codecs::CODEC_ID_PCM_S16BE
        || *id == codecs::CODEC_ID_PCM_S16LE_PLANAR
        || *id == codecs::CODEC_ID_PCM_S16BE_PLANAR
    {
        Some("pcm_s16")
    } else if *id == codecs::CODEC_ID_PCM_F32LE
        || *id == codecs::CODEC_ID_PCM_F32BE
        || *id == codecs::CODEC_ID_PCM_F32LE_PLANAR
        || *id == codecs::CODEC_ID_PCM_F32BE_PLANAR
    {
        Some("pcm_f32")
    } else {
        None
    };
    known.unwrap_or(format_name).to_string()
}

// Определяет длительность аудиофайла из его заголовков и метаданных,
// без полного декодирования. Причину ошибки (открытие, probe, нет дорожки)
// сохраняет, чтобы вызывающий мог её показать.
pub fn probe_duration_result(path: &Path) -> anyhow::Result<Option<Duration>> {
    Ok(probe_metadata(path)?.duration)
}

// Упрощённый вариант для вызовов, где причина не нужна: `None` означает
// либо неизвестную длительность, либо ошибку чтения файла.
pub fn probe_duration(path: &Path) -> Option<Duration> {
    probe_duration_result(path).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    // Генерирует простой WAV-файл (PCM 16-bit mono) заданной длительности.
    fn write_wav(path: &Path, sample_rate: u32, seconds: u32) {
        let n_samples = sample_rate * seconds;
        let data_len = n_samples * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);

        let mut f = File::create(path).unwrap();
        f.write_all(&wav).unwrap();
    }

    // RIFF INFO-тег: id, размер, значение с нулём и выравниванием до чётного.
    fn info_chunk(id: &[u8; 4], text: &str) -> Vec<u8> {
        let mut value = text.as_bytes().to_vec();
        value.push(0);
        if !value.len().is_multiple_of(2) {
            value.push(0);
        }
        let mut chunk = Vec::new();
        chunk.extend_from_slice(id);
        chunk.extend_from_slice(&(value.len() as u32).to_le_bytes());
        chunk.extend_from_slice(&value);
        chunk
    }

    fn write_tagged_wav(path: &Path, artist: &str, album: &str, title: &str) {
        let data_len = 44100u32 * 2;
        let info = [
            info_chunk(b"IART", artist),
            info_chunk(b"IPAL", album),
            info_chunk(b"INAM", title),
        ]
        .concat();
        let list_len = 4 + info.len() as u32;
        let riff_len = 4 + 8 + 16 + 8 + list_len + 8 + data_len;

        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 2).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"LIST");
        wav.extend_from_slice(&list_len.to_le_bytes());
        wav.extend_from_slice(b"INFO");
        wav.extend_from_slice(&info);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);

        File::create(path)
            .expect("тестовый WAV не создался")
            .write_all(&wav)
            .expect("тестовый WAV не записался");
    }

    #[test]
    fn probe_wav_duration() {
        let dir = std::env::temp_dir();
        let path = dir.join("rap_probe_test_1s.wav");
        write_wav(&path, 44100, 1);
        let dur = probe_duration(&path).expect("длительность должна определиться");
        assert!((dur.as_secs_f64() - 1.0).abs() < 0.05);
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn probe_wav_duration_10s() {
        let dir = std::env::temp_dir();
        let path = dir.join("rap_probe_test_10s.wav");
        write_wav(&path, 22050, 10);
        let dur = probe_duration(&path).expect("длительность должна определиться");
        assert!((dur.as_secs_f64() - 10.0).abs() < 0.05);
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn probe_missing_file() {
        let path = Path::new("/nonexistent/definitely_missing.mp3");
        assert_eq!(probe_duration(path), None);
        let error = probe_metadata(path).expect_err("отсутствующий файл — ошибка");
        let message = format!("{error:#}");
        assert!(message.contains("файл не найден"), "{message}");
        assert!(message.contains("definitely_missing.mp3"), "{message}");
    }

    #[test]
    fn probe_not_audio() {
        let dir = std::env::temp_dir();
        let path = dir.join("rap_probe_test.txt");
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(probe_duration(&path), None);
        let error = probe_metadata(&path).expect_err("не аудиофайл — ошибка");
        assert!(
            format!("{error:#}").contains(&path.display().to_string()),
            "{error:#}"
        );
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn probe_wav_metadata() {
        let path = std::env::temp_dir().join(format!("rap_meta_test_{}.wav", std::process::id()));
        write_wav(&path, 44100, 2);
        let meta = probe_metadata(&path).expect("метаданные должны прочитаться");
        assert!(
            meta.duration
                .is_some_and(|d| (d.as_secs_f64() - 2.0).abs() < 0.05)
        );
        assert_eq!(meta.sample_rate, Some(44100));
        assert_eq!(meta.channels, Some(1));
        assert_eq!(meta.codec.as_deref(), Some("pcm_s16"));
        // 88200 сэмплов * 2 байта = 176400 байт за 2 секунды ≈ 705600 бит/с.
        assert!(
            meta.bitrate
                .is_some_and(|b| (700_000..710_000).contains(&b))
        );
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn codec_name_fallback() {
        assert_eq!(codec_name(&CODEC_ID_NULL_AUDIO, "wav"), "wav");
        assert_eq!(codec_name(&codecs::CODEC_ID_FLAC, "flac"), "flac");
    }

    #[test]
    fn codec_names_for_known_ids() {
        assert_eq!(codec_name(&codecs::CODEC_ID_MP3, "mp3"), "mp3");
        assert_eq!(codec_name(&codecs::CODEC_ID_AAC, "mp4"), "aac");
        assert_eq!(codec_name(&codecs::CODEC_ID_OPUS, "ogg"), "opus");
        assert_eq!(codec_name(&codecs::CODEC_ID_VORBIS, "ogg"), "vorbis");
        assert_eq!(codec_name(&codecs::CODEC_ID_PCM_F32LE, "wav"), "pcm_f32");
        assert_eq!(codec_name(&codecs::CODEC_ID_PCM_S16BE, "wav"), "pcm_s16");
    }

    #[test]
    fn probe_reads_riff_info_tags() {
        let path = std::env::temp_dir().join(format!("rap_meta_tags_{}.wav", std::process::id()));
        write_tagged_wav(&path, "Исполнитель", "Альбом", "Композиция");
        let meta = probe_metadata(&path).expect("метаданные должны прочитаться");
        assert_eq!(meta.artist.as_deref(), Some("Исполнитель"));
        assert_eq!(meta.album.as_deref(), Some("Альбом"));
        assert_eq!(meta.title.as_deref(), Some("Композиция"));
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn probe_directory_is_error_not_panic() {
        let dir = std::env::temp_dir().join(format!("rap_meta_dir_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let error = probe_metadata(&dir).expect_err("папка не аудиофайл");
        assert!(
            format!("{error:#}").contains(&dir.display().to_string()),
            "{error:#}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn riff_fallback_ignores_truncated_and_broken_chunks() {
        let dir = std::env::temp_dir().join(format!("rap_meta_bad_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let short = dir.join("short.bin");
        std::fs::write(&short, b"RIF").unwrap();
        assert_eq!(riff_info_tags(&short), (None, None, None));

        let broken = dir.join("broken.bin");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        bytes.extend_from_slice(b"WAVEIART\x08\x00\x00\x00name");
        std::fs::write(&broken, bytes).unwrap();
        assert_eq!(riff_info_tags(&broken), (None, None, None));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn riff_fallback_finds_tags_after_large_data_chunk() {
        let dir = std::env::temp_dir().join(format!("rap_meta_large_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("large.wav");

        // INFO-чанки лежат после data длиной больше прежнего лимита 4 МиБ.
        let data_len = 4 * 1024 * 1024 + 16;
        let info = [
            info_chunk(b"IART", "Исполнитель"),
            info_chunk(b"INAM", "Композиция"),
        ]
        .concat();
        let list_len = 4 + info.len() as u32;
        let riff_len = 4 + 8 + 16 + 8 + data_len + 8 + list_len;

        let mut file = File::create(&path).unwrap();
        file.write_all(b"RIFF").unwrap();
        file.write_all(&riff_len.to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&44100u32.to_le_bytes()).unwrap();
        file.write_all(&(44100u32 * 2).to_le_bytes()).unwrap();
        file.write_all(&2u16.to_le_bytes()).unwrap();
        file.write_all(&16u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&data_len.to_le_bytes()).unwrap();
        let zeros = vec![0u8; 64 * 1024];
        let mut remaining = data_len;
        while remaining > 0 {
            let n = remaining.min(zeros.len() as u32) as usize;
            file.write_all(&zeros[..n]).unwrap();
            remaining -= n as u32;
        }
        file.write_all(b"LIST").unwrap();
        file.write_all(&list_len.to_le_bytes()).unwrap();
        file.write_all(b"INFO").unwrap();
        file.write_all(&info).unwrap();
        drop(file);

        assert_eq!(
            riff_info_tags(&path),
            (Some("Исполнитель".into()), None, Some("Композиция".into()))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn zero_sample_rate_never_panics() {
        assert_eq!(duration_from_frames(100, 0), None);
        assert_eq!(duration_from_frames(0, 0), None);
        assert_eq!(
            duration_from_frames(48000, 48000),
            Some(Duration::from_secs(1))
        );
    }

    #[test]
    fn duration_from_frames_zero_sample_rate_is_none() {
        assert_eq!(duration_from_frames(1, 0), None);
        assert_eq!(duration_from_frames(u64::MAX, 0), None);
    }

    #[test]
    fn duration_from_frames_fractional_seconds() {
        assert_eq!(
            duration_from_frames(44100, 48000),
            Some(Duration::from_micros(918_750))
        );
        assert_eq!(
            duration_from_frames(96000, 48000),
            Some(Duration::from_secs(2))
        );
    }

    #[test]
    fn probe_duration_result_keeps_reason() {
        let dir = std::env::temp_dir().join(format!("rap_probe_err_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let missing = dir.join("missing.wav");
        let err = probe_duration_result(&missing).expect_err("отсутствующий файл — ошибка");
        assert!(format!("{err:#}").contains("файл не найден"));
        assert_eq!(probe_duration(&missing), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
