use std::fs::File;
use std::io::BufReader;

use anyhow::{Context, anyhow};
use rodio::Source;

use crate::audio_engine::DecodeErrorSink;
use crate::audio_engine::decoder::{OpusSource, SymphoniaSource};

// Открывает аудиофайл в блокирующем потоке и готовит источник для плеера.
// Ошибки (нет файла, битый файл, сбой задачи) возвращаются наружу —
// цикл движка решает, что с ними делать.
pub async fn open_source(path: &str, channels: u16) -> anyhow::Result<Box<dyn Source + Send>> {
    open_source_with_errors(path, channels, DecodeErrorSink::default()).await
}

// То же, но с слотом для ошибок декодирования уже после открытия файла:
// источник живёт внутри rodio, и спросить его напрямую больше нельзя.
pub async fn open_source_with_errors(
    path: &str,
    channels: u16,
    errors: DecodeErrorSink,
) -> anyhow::Result<Box<dyn Source + Send>> {
    let path = path.to_owned();

    let source = tokio::task::spawn_blocking(move || -> anyhow::Result<Box<dyn Source + Send>> {
        let file = File::open(&path).with_context(|| format!("не удалось открыть файл: {path}"))?;

        let source: Box<dyn Source + Send> = match path.rsplit('.').next() {
            Some(ext) if ext.eq_ignore_ascii_case("opus") => {
                Box::new(OpusSource::new(BufReader::new(file), channels, errors)?)
            }
            _ => Box::new(SymphoniaSource::new(file, errors)?),
        };
        Ok(source)
    })
    .await
    .map_err(|e| anyhow!("задача открытия файла завершилась ошибкой: {e}"))??;

    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::{Path, PathBuf};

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
        File::create(path)
            .expect("тестовый WAV не создался")
            .write_all(&wav)
            .expect("тестовый WAV не записался");
    }

    fn test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rap_source_{name}_{}.wav", std::process::id()))
    }

    #[tokio::test]
    async fn opens_wav_source() {
        let path = test_path("wav");
        write_wav(&path, 44100, 1);
        let mut source = open_source(&path.to_string_lossy(), 2)
            .await
            .expect("WAV должен открыться");
        assert_eq!(source.sample_rate().get(), 44100);
        assert_eq!(source.channels().get(), 1);
        assert_eq!(source.total_duration(), None);
        assert_eq!(source.next(), Some(0.0));
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn missing_file_is_error() {
        let path = test_path("missing");
        assert!(open_source(&path.to_string_lossy(), 2).await.is_err());
    }

    #[tokio::test]
    async fn unrecognized_file_is_error() {
        let path = test_path("garbage");
        std::fs::write(&path, b"not audio").expect("тестовый файл не записался");
        assert!(open_source(&path.to_string_lossy(), 2).await.is_err());
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn broken_opus_is_error() {
        let path =
            std::env::temp_dir().join(format!("rap_source_broken_{}.opus", std::process::id()));
        std::fs::write(&path, b"not ogg").expect("тестовый файл не записался");
        assert!(open_source(&path.to_string_lossy(), 2).await.is_err());
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }
}
