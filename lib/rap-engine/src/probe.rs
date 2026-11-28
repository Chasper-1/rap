use std::fs::File;
use std::path::Path;
use std::time::Duration;

use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::{AudioCodecId, CODEC_ID_NULL_AUDIO, well_known as codecs};
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::StandardTag;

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

// Читает метаданные файла через symphonia. `None` — файл не открылся
// или формат не распознан как аудио.
pub fn probe_metadata(path: &Path) -> Option<TrackMeta> {
    let file = File::open(path).ok()?;
    let size = file.metadata().ok().map(|m| m.len());
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut reader = symphonia::default::get_probe()
        .probe(
            &Hint::new(),
            mss,
            FormatOptions::default(),
            Default::default(),
        )
        .ok()?;

    // Клонируем параметры и длительность: дальше reader понадобится
    // изменяемо (для чтения тегов).
    let (params, frames, track_duration, track_time_base, format_name) = {
        let track = reader.tracks().iter().find(|t| match &t.codec_params {
            Some(CodecParameters::Audio(p)) => p.codec != CODEC_ID_NULL_AUDIO,
            _ => false,
        })?;
        let params = match &track.codec_params {
            Some(CodecParameters::Audio(p)) => p.clone(),
            _ => return None,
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
        .map(|(n, rate)| Duration::from_secs_f64(n as f64 / rate as f64))
        .or_else(|| {
            track_time_base
                .zip(track_duration)
                .and_then(|(base, dur)| base.calc_duration(dur))
                .map(|time| Duration::from_secs_f64(time.as_secs_f64()))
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

    Some(meta)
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
// без полного декодирования.
//
// Возвращает `None`, если формат не распознан или длительность
// не указана в метаданных (например, потоковый формат).
pub fn probe_duration(path: &Path) -> Option<Duration> {
    probe_metadata(path).and_then(|m| m.duration)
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
        assert_eq!(
            probe_duration(Path::new("/nonexistent/definitely_missing.mp3")),
            None
        );
        assert_eq!(
            probe_metadata(Path::new("/nonexistent/definitely_missing.mp3")),
            None
        );
    }

    #[test]
    fn probe_not_audio() {
        let dir = std::env::temp_dir();
        let path = dir.join("rap_probe_test.txt");
        std::fs::write(&path, b"hello").unwrap();
        assert_eq!(probe_duration(&path), None);
        assert_eq!(probe_metadata(&path), None);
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
}
