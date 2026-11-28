use std::fs::File;
use std::io::BufReader;

use anyhow::{Context, anyhow};
use rodio::Source;

use crate::audio_engine::decoder::{OpusSource, SymphoniaSource};

// Открывает аудиофайл в блокирующем потоке и готовит источник для плеера.
// Ошибки (нет файла, битый файл, сбой задачи) возвращаются наружу —
// цикл движка решает, что с ними делать.
pub async fn open_source(path: &str, channels: u16) -> anyhow::Result<Box<dyn Source + Send>> {
    let path = path.to_owned();

    let source = tokio::task::spawn_blocking(move || -> anyhow::Result<Box<dyn Source + Send>> {
        let file = File::open(&path).with_context(|| format!("не удалось открыть файл: {path}"))?;

        let source: Box<dyn Source + Send> = match path.rsplit('.').next() {
            Some(ext) if ext.eq_ignore_ascii_case("opus") => Box::new(
                OpusSource::new(BufReader::new(file), channels)
                    .ok_or_else(|| anyhow!("не удалось открыть Opus-поток: {path}"))?,
            ),
            _ => Box::new(
                SymphoniaSource::new(file).ok_or_else(|| anyhow!("формат не распознан: {path}"))?,
            ),
        };
        Ok(source)
    })
    .await
    .map_err(|e| anyhow!("задача открытия файла завершилась ошибкой: {e}"))??;

    Ok(source)
}
