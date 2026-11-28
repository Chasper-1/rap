use std::fs::File;
use std::io::{self, BufReader};

use anyhow::anyhow;
use rap_i18n::Strings;

use crate::audio_engine::DecodeErrorSink;
use crate::audio_engine::decoder::{OpusSource, SymphoniaSource};
use crate::audio_engine::source::PcmSource;

// Открывает аудиофайл и готовит источник для плеера.
// Ошибки (нет файла, битый файл) возвращаются наружу —
// цикл движка решает, что с ними делать.
pub fn open_source(path: &str, channels: u16) -> anyhow::Result<Box<dyn PcmSource + Send>> {
    open_source_with_errors(path, channels, DecodeErrorSink::default(), &Strings::default())
}

// То же, но с слотом для ошибок декодирования уже после открытия файла:
// источник живёт внутри движка, и спросить его напрямую больше нельзя.
pub fn open_source_with_errors(
    path: &str,
    channels: u16,
    errors: DecodeErrorSink,
    strings: &Strings,
) -> anyhow::Result<Box<dyn PcmSource + Send>> {
    let file = File::open(path).map_err(|e| {
        let message = match e.kind() {
            io::ErrorKind::NotFound => strings.error_file_not_found_with(path),
            io::ErrorKind::PermissionDenied => strings.error_file_permission_with(path),
            io::ErrorKind::IsADirectory => strings.error_file_is_dir_with(path),
            _ => strings.error_file_io_with(path),
        };
        anyhow!(message)
    })?;

    let source: Box<dyn PcmSource + Send> = match path.rsplit('.').next() {
        Some(ext) if ext.eq_ignore_ascii_case("opus") => {
            Box::new(OpusSource::new(BufReader::new(file), channels, errors)?)
        }
        _ => Box::new(SymphoniaSource::new(file, errors)?),
    };
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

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

    #[test]
    fn opens_wav_source() {
        let path = test_path("wav");
        write_wav(&path, 44100, 1);
        let mut source = open_source(&path.to_string_lossy(), 2).expect("WAV должен открыться");
        assert_eq!(source.sample_rate(), 44100);
        assert_eq!(source.channels(), 1);
        assert_eq!(source.total_duration(), None);
        assert_eq!(source.next_sample(), Some(0.0));
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn missing_file_is_error() {
        let path = test_path("missing");
        assert!(open_source(&path.to_string_lossy(), 2).is_err());
    }

    #[test]
    fn unrecognized_file_is_error() {
        let path = test_path("garbage");
        std::fs::write(&path, b"not audio").expect("тестовый файл не записался");
        assert!(open_source(&path.to_string_lossy(), 2).is_err());
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn broken_opus_is_error() {
        let path =
            std::env::temp_dir().join(format!("rap_source_broken_{}.opus", std::process::id()));
        std::fs::write(&path, b"not ogg").expect("тестовый файл не записался");
        assert!(open_source(&path.to_string_lossy(), 2).is_err());
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn uppercase_wav_extension_opens() {
        let path = test_path("upper").with_extension("WAV");
        write_wav(&path, 22050, 1);
        let source = open_source(&path.to_string_lossy(), 2).expect("WAV должен открыться");
        assert_eq!(source.sample_rate(), 22050);
        assert_eq!(source.channels(), 1);
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[test]
    fn wav_seek_is_supported() {
        let path = test_path("seek");
        write_wav(&path, 8000, 1);
        let mut source = open_source(&path.to_string_lossy(), 2).expect("WAV должен открыться");
        source
            .try_seek(Duration::from_millis(500))
            .expect("перемотка должна работать");
        assert_eq!(source.next_sample(), Some(0.0));
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }
}
