use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

type DataCallback = Box<dyn FnMut(&mut [f32], u32, u16) + Send + 'static>;

/// Запущенный аудиопоток вывода. При drop поток останавливается.
pub struct OutputStream {
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

impl OutputStream {
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }
}

/// Открывает устройство вывода по умолчанию и запускает поток.
///
/// `data_cb` вызывается из аудиопотока и должна заполнить буфер `data`
/// interleaved f32-сэмплами. Параметры `(sample_rate, channels)` передаются
/// на случай, если бэкенд выбрал конфигурацию, отличную от запрошенной.
pub fn open_default_output(
    requested_sample_rate: u32,
    _requested_channels: u16,
    mut data_cb: DataCallback,
) -> anyhow::Result<OutputStream> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .context("аудиоустройство вывода не найдено")?;

    let supported = device
        .default_output_config()
        .context("не удалось получить конфигурацию аудиовыхода")?;

    let sample_rate = if supported.sample_rate() == requested_sample_rate {
        requested_sample_rate
    } else {
        supported.sample_rate()
    };
    let channels = supported.channels();

    let config = cpal::StreamConfig {
        channels,
        sample_rate,
        buffer_size: cpal::BufferSize::Default,
    };

    let err_fn = |err| {
        eprintln!("ошибка аудиопотока: {err}");
    };

    let cb_channels = channels;
    let cb_rate = sample_rate;
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                data_cb(data, cb_rate, cb_channels);
            },
            err_fn,
            None,
        )
        .map_err(|e| anyhow!("не удалось открыть аудиовыход: {e}"))?;

    stream
        .play()
        .map_err(|e| anyhow!("не удалось запустить аудиовыход: {e}"))?;

    Ok(OutputStream {
        _stream: stream,
        sample_rate,
        channels,
    })
}
