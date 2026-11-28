use super::commands::AudioCmd;
use super::error_sink::DecodeErrorSink;
use super::output;
use super::source::PcmSource;
use super::source_factory;
use super::status::EngineStatus;

use anyhow::anyhow;
use rap_i18n::Strings;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FADE: Duration = Duration::from_millis(40);
const FADE_STEPS: u32 = 12;
const TICK: Duration = Duration::from_millis(50);

struct Playback {
    source: Option<Box<dyn PcmSource + Send>>,
    gain: f32,
    paused: bool,
    pos_frames: u64,
    source_rate: u32,
    source_channels: u16,
    // Фракционная позиция для линейной интерполяции при ресемплинге.
    resample_frac: f64,
    // Последний кадр источника (interleaved) для интерполяции.
    last_frame: Vec<f32>,
    next_frame: Vec<f32>,
    next_frame_valid: bool,
    finished: bool,
    // Буферы переиспользуются между кадрами: в аудиопотоке нельзя
    // выделять память на каждый сэмпл.
    out_frame: Vec<f32>,
    src_frame: Vec<f32>,
}

impl Playback {
    fn new() -> Self {
        Self {
            source: None,
            gain: 1.0,
            paused: false,
            pos_frames: 0,
            source_rate: 48000,
            source_channels: 2,
            resample_frac: 0.0,
            last_frame: Vec::new(),
            next_frame: Vec::new(),
            next_frame_valid: false,
            finished: true,
            out_frame: Vec::new(),
            src_frame: Vec::new(),
        }
    }

    fn set_source(&mut self, source: Box<dyn PcmSource + Send>) {
        self.source_rate = source.sample_rate().max(1);
        self.source_channels = source.channels().max(1);
        self.pos_frames = 0;
        self.resample_frac = 0.0;
        self.last_frame.clear();
        self.last_frame.resize(self.source_channels as usize, 0.0);
        self.next_frame.clear();
        self.next_frame.resize(self.source_channels as usize, 0.0);
        self.out_frame.clear();
        self.out_frame.resize(self.source_channels as usize, 0.0);
        self.src_frame.clear();
        self.src_frame.reserve(self.source_channels as usize);
        self.next_frame_valid = false;
        self.finished = false;
        self.source = Some(source);
        self.prime_resampler();
    }

    fn clear_source(&mut self) {
        self.source = None;
        self.finished = true;
        self.pos_frames = 0;
        self.resample_frac = 0.0;
        self.next_frame_valid = false;
    }

    fn prime_resampler(&mut self) {
        if self.read_source_frame() {
            self.last_frame.clear();
            self.last_frame.extend_from_slice(&self.src_frame);
            self.next_frame.clear();
            self.next_frame.extend_from_slice(&self.src_frame);
            self.next_frame_valid = true;
        } else {
            self.finished = true;
            self.next_frame_valid = false;
        }
    }

    // Читает один кадр в переиспользуемый буфер. Больше не выделяет Vec
    // на каждый вызов — это место было главным пожирателем памяти.
    fn read_source_frame(&mut self) -> bool {
        let Some(src) = self.source.as_mut() else {
            return false;
        };
        let ch = self.source_channels as usize;
        self.src_frame.clear();
        for _ in 0..ch {
            let Some(sample) = src.next_sample() else {
                return false;
            };
            self.src_frame.push(sample);
        }
        true
    }

    fn output_position(&self, out_rate: u32) -> Duration {
        if out_rate == 0 {
            return Duration::ZERO;
        }
        // Позиция по фактически выданным кадрам источника.
        let secs = self.pos_frames as f64 / self.source_rate as f64;
        Duration::from_secs_f64(secs.max(0.0))
    }

    fn fill_output(&mut self, data: &mut [f32], out_rate: u32, out_channels: u16) {
        let out_ch = out_channels.max(1) as usize;
        let frames = data.len() / out_ch;
        // Копируем до вызова next_output_frame: тот заимствует self.
        let gain = self.gain;
        for i in 0..frames {
            let sample_frame = if self.paused || self.finished || self.source.is_none() {
                None
            } else {
                self.next_output_frame(out_rate)
            };

            for c in 0..out_ch {
                let v = match &sample_frame {
                    Some(frame) => {
                        let src_c = if c < frame.len() { c } else { 0 };
                        frame[src_c] * gain
                    }
                    None => 0.0,
                };
                data[i * out_ch + c] = v.clamp(-1.0, 1.0);
            }
        }
        for s in &mut data[frames * out_ch..] {
            *s = 0.0;
        }
    }

    fn next_output_frame(&mut self, out_rate: u32) -> Option<&[f32]> {
        if !self.next_frame_valid {
            self.finished = true;
            return None;
        }

        let src_rate = self.source_rate as f64;
        let out_rate_f = out_rate.max(1) as f64;
        let step = src_rate / out_rate_f;
        let ch = self.source_channels as usize;
        let frac = self.resample_frac;
        self.out_frame.clear();
        for c in 0..ch {
            let a = self.last_frame.get(c).copied().unwrap_or(0.0);
            let b = self.next_frame.get(c).copied().unwrap_or(a);
            self.out_frame.push(a + (b - a) * frac as f32);
        }

        self.resample_frac += step;
        while self.resample_frac >= 1.0 {
            self.resample_frac -= 1.0;
            self.pos_frames = self.pos_frames.saturating_add(1);
            // Меняем уже выделенные буферы местами, без take + нового Vec.
            std::mem::swap(&mut self.last_frame, &mut self.next_frame);
            if self.read_source_frame() {
                self.next_frame.clear();
                self.next_frame.extend_from_slice(&self.src_frame);
                self.next_frame_valid = true;
            } else {
                self.next_frame.clear();
                self.next_frame.resize(ch, 0.0);
                self.next_frame_valid = false;
                self.finished = true;
                break;
            }
        }

        Some(&self.out_frame)
    }

    fn try_seek(&mut self, pos: Duration) -> anyhow::Result<()> {
        let Some(src) = self.source.as_mut() else {
            return Ok(());
        };
        src.try_seek(pos)?;
        self.pos_frames = (pos.as_secs_f64() * self.source_rate as f64) as u64;
        self.resample_frac = 0.0;
        self.finished = false;
        self.prime_resampler();
        Ok(())
    }
}

struct Shared {
    playback: Mutex<Playback>,
    status: Arc<Mutex<EngineStatus>>,
    out_rate: Mutex<u32>,
    strings: Strings,
}

fn fade_to(shared: &Arc<Shared>, target: f32) {
    let from = {
        let p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
        p.gain
    };
    if (from - target).abs() < 1e-4 {
        return;
    }
    for i in 1..=FADE_STEPS {
        let t = i as f32 / FADE_STEPS as f32;
        let g = from + (target - from) * t;
        shared
            .playback
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .gain = g;
        std::thread::sleep(FADE / FADE_STEPS);
    }
    shared
        .playback
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .gain = target;
}

fn publish_status(shared: &Arc<Shared>, errors: &[String]) {
    let (pos, is_paused, gain, is_empty) = {
        let p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
        let out_rate = *shared.out_rate.lock().unwrap_or_else(|e| e.into_inner());
        let pos = p.output_position(out_rate.max(p.source_rate));
        (pos, p.paused, p.gain, p.finished || p.source.is_none())
    };
    let mut st = shared.status.lock().unwrap_or_else(|e| e.into_inner());
    *st = EngineStatus {
        position: pos,
        is_paused,
        volume: gain,
        is_empty,
        error: (!errors.is_empty()).then(|| errors.join("; ")),
    };
}

fn remember_error(errors: &mut Vec<String>, message: String) {
    if !errors.contains(&message) {
        errors.push(message);
    }
}

fn merge_decode_error(errors: &mut Vec<String>, sink: &DecodeErrorSink) {
    if let Some(message) = sink.take() {
        remember_error(errors, message);
    }
}

fn handle_command(
    cmd: AudioCmd,
    shared: &Arc<Shared>,
    target_gain: &mut f32,
    errors: &mut Vec<String>,
    decode_errors: &mut DecodeErrorSink,
) {
    match cmd {
        AudioCmd::Play { path, channels } => {
            *decode_errors = DecodeErrorSink::default();
            match source_factory::open_source_with_errors(&path, channels, decode_errors.clone(), &shared.strings) {
                Ok(src) => {
                    fade_to(shared, 0.0);
                    {
                        let mut p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
                        p.set_source(src);
                        p.paused = false;
                        p.gain = 0.0;
                    }
                    fade_to(shared, *target_gain);
                    errors.clear();
                }
                Err(e) => remember_error(errors, format!("{e:#}")),
            }
        }
        AudioCmd::PlayPaused {
            path,
            channels,
            seek_secs,
        } => {
            *decode_errors = DecodeErrorSink::default();
            match source_factory::open_source_with_errors(&path, channels, decode_errors.clone(), &shared.strings) {
                Ok(src) => {
                    fade_to(shared, 0.0);
                    {
                        let mut p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
                        p.set_source(src);
                        p.paused = true;
                        p.gain = 0.0;
                        if seek_secs > 0
                            && let Err(e) = p.try_seek(Duration::from_secs(seek_secs))
                        {
                            remember_error(errors, format!("{e:#}"));
                        }
                    }
                    errors.clear();
                }
                Err(e) => remember_error(errors, format!("{e:#}")),
            }
        }
        AudioCmd::Stop => {
            fade_to(shared, 0.0);
            {
                let mut p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
                p.clear_source();
                p.paused = false;
            }
            *decode_errors = DecodeErrorSink::default();
            errors.clear();
        }
        AudioCmd::Pause => {
            fade_to(shared, 0.0);
            shared
                .playback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .paused = true;
        }
        AudioCmd::Resume => {
            shared
                .playback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .paused = false;
            fade_to(shared, *target_gain);
        }
        AudioCmd::Volume(v) => {
            *target_gain = v;
            shared
                .playback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .gain = v;
        }
        AudioCmd::Seek(d) => {
            let res = shared
                .playback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_seek(d);
            if let Err(e) = res {
                remember_error(errors, format!("{e:#}"));
            }
        }
        AudioCmd::SeekRelative(offset) => {
            let cur = {
                let p = shared.playback.lock().unwrap_or_else(|e| e.into_inner());
                let secs = p.pos_frames as f64 / p.source_rate.max(1) as f64;
                Duration::from_secs_f64(secs.max(0.0))
            };
            let target = seek_target(cur, offset);
            let res = shared
                .playback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .try_seek(target);
            if let Err(e) = res {
                remember_error(errors, format!("{e:#}"));
            }
        }
    }
}

fn engine_loop(cmd_rx: Receiver<AudioCmd>, shared: Arc<Shared>, shutdown: Arc<AtomicBool>) {
    let mut target_gain: f32 = 1.0;
    let mut errors: Vec<String> = Vec::new();
    let mut decode_errors = DecodeErrorSink::default();

    while !shutdown.load(Ordering::Relaxed) {
        match cmd_rx.recv_timeout(TICK) {
            Ok(cmd) => {
                handle_command(
                    cmd,
                    &shared,
                    &mut target_gain,
                    &mut errors,
                    &mut decode_errors,
                );
                merge_decode_error(&mut errors, &decode_errors);
                publish_status(&shared, &errors);
            }
            Err(RecvTimeoutError::Timeout) => {
                merge_decode_error(&mut errors, &decode_errors);
                publish_status(&shared, &errors);
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

pub struct AudioEngine {
    cmd_tx: SyncSender<AudioCmd>,
    status: Arc<Mutex<EngineStatus>>,
    shutdown: Arc<AtomicBool>,
    task_handle: Option<std::thread::JoinHandle<()>>,
    _output: output::OutputStream,
}

impl AudioEngine {
    pub fn new(strings: Strings) -> anyhow::Result<Self> {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<AudioCmd>(64);
        let status = Arc::new(Mutex::new(EngineStatus::default()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let shared = Arc::new(Shared {
            playback: Mutex::new(Playback::new()),
            status: status.clone(),
            out_rate: Mutex::new(48000),
            strings,
        });

        let shared_for_cb = shared.clone();
        let output = output::open_default_output(
            48000,
            2,
            Box::new(move |data: &mut [f32], rate: u32, channels: u16| {
                *shared_for_cb
                    .out_rate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = rate;
                let mut p = shared_for_cb
                    .playback
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                p.fill_output(data, rate, channels);
            }),
        )?;

        let shared_for_thread = shared.clone();
        let shutdown_for_thread = shutdown.clone();
        let task_handle = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine_loop(cmd_rx, shared_for_thread.clone(), shutdown_for_thread);
            }));
            if let Err(payload) = result {
                let message = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "неизвестная паника".to_string()
                };
                let mut slot = shared_for_thread
                    .status
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                slot.error = Some(format!("движок остановлен: {message}"));
            }
        });

        Ok(Self {
            cmd_tx,
            status,
            shutdown,
            task_handle: Some(task_handle),
            _output: output,
        })
    }

    pub fn play(&self, path: &str) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Play {
                path: path.to_string(),
                channels: 2,
            })
            .map_err(|_| anyhow!("движок не принял команду play"))
    }

    pub fn stop(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Stop)
            .map_err(|_| anyhow!("движок не принял команду stop"))
    }

    pub fn play_paused(&self, path: &str, seek_secs: u64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::PlayPaused {
                path: path.to_string(),
                channels: 2,
                seek_secs,
            })
            .map_err(|_| anyhow!("движок не принял команду play_paused"))
    }

    pub fn pause(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Pause)
            .map_err(|_| anyhow!("движок не принял команду pause"))
    }

    pub fn resume(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Resume)
            .map_err(|_| anyhow!("движок не принял команду resume"))
    }

    fn status_snapshot(&self) -> EngineStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_paused(&self) -> bool {
        self.status_snapshot().is_paused
    }
    pub fn is_empty(&self) -> bool {
        self.status_snapshot().is_empty
    }
    pub fn get_current_pos(&self) -> u64 {
        self.status_snapshot().position.as_secs()
    }

    pub fn get_volume(&self) -> f32 {
        gain_to_volume(self.status_snapshot().volume)
    }

    pub fn error(&self) -> Option<String> {
        self.status_snapshot().error
    }

    pub fn set_volume(&self, vol: f32) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Volume(volume_to_gain(vol)))
            .map_err(|_| anyhow!("движок не принял команду set_volume"))
    }

    pub fn seek_to(&self, seconds: u64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Seek(Duration::from_secs(seconds)))
            .map_err(|_| anyhow!("движок не принял команду seek_to"))
    }

    pub fn seek_relative(&self, offset_secs: i64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::SeekRelative(offset_secs))
            .map_err(|_| anyhow!("движок не принял команду seek_relative"))
    }

    pub fn shutdown(&mut self) -> anyhow::Result<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.task_handle.take()
            && handle.join().is_err()
        {
            return Err(anyhow!("поток движка завершился паникой"));
        }
        Ok(())
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.task_handle.take() {
            let _ = handle.join();
        }
    }
}

pub fn gain_to_volume(gain: f32) -> f32 {
    if gain <= 0.0 {
        return 0.0;
    }
    (f32::ln(gain * (f32::exp(5.0) - 1.0) + 1.0) / 5.0).clamp(0.0, 1.0)
}

pub fn volume_to_gain(vol: f32) -> f32 {
    let v = vol.clamp(0.0, 1.0);
    (f32::exp(v * 5.0) - 1.0) / (f32::exp(5.0) - 1.0)
}

fn seek_target(current: Duration, offset: i64) -> Duration {
    if offset >= 0 {
        current.saturating_add(Duration::from_secs(offset as u64))
    } else {
        current.saturating_sub(Duration::from_secs(offset.unsigned_abs()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestSource {
        samples: Vec<f32>,
        rate: u32,
        channels: u16,
        pos: usize,
    }

    impl TestSource {
        fn new(samples: Vec<f32>, rate: u32, channels: u16) -> Self {
            Self {
                samples,
                rate,
                channels,
                pos: 0,
            }
        }
    }

    impl PcmSource for TestSource {
        fn channels(&self) -> u16 {
            self.channels
        }

        fn sample_rate(&self) -> u32 {
            self.rate
        }

        fn next_sample(&mut self) -> Option<f32> {
            let sample = *self.samples.get(self.pos)?;
            self.pos += 1;
            Some(sample)
        }

        fn try_seek(&mut self, pos: Duration) -> anyhow::Result<()> {
            let frame = (pos.as_secs_f64() * self.rate as f64) as usize;
            self.pos = frame
                .saturating_mul(self.channels as usize)
                .min(self.samples.len());
            Ok(())
        }
    }

    fn playback_with(source: TestSource) -> Playback {
        let mut playback = Playback::new();
        playback.set_source(Box::new(source));
        playback
    }

    fn fill(playback: &mut Playback, rate: u32, channels: u16, frames: usize) -> Vec<f32> {
        let mut data = vec![0.0; frames * channels as usize];
        playback.fill_output(&mut data, rate, channels);
        data
    }

    #[test]
    fn no_source_is_silent() {
        let mut playback = Playback::new();
        assert_eq!(fill(&mut playback, 48000, 2, 3), vec![0.0; 6]);
    }

    #[test]
    fn empty_source_is_silent_and_finished() {
        let mut playback = playback_with(TestSource::new(Vec::new(), 48000, 2));
        assert!(playback.finished);
        assert_eq!(fill(&mut playback, 48000, 2, 4), vec![0.0; 8]);
    }

    #[test]
    fn finished_source_stays_silent() {
        let mut playback = playback_with(TestSource::new(vec![1.0], 48000, 1));
        assert_eq!(fill(&mut playback, 48000, 1, 4), vec![1.0, 0.0, 0.0, 0.0]);
        assert!(playback.finished);
    }

    #[test]
    fn gain_is_applied_and_clamped() {
        let mut playback = playback_with(TestSource::new(vec![0.5], 48000, 1));
        playback.gain = 4.0;
        assert_eq!(fill(&mut playback, 48000, 1, 2), vec![1.0, 0.0]);
    }

    #[test]
    fn paused_playback_writes_silence_without_consuming_source() {
        let mut playback = playback_with(TestSource::new(vec![1.0; 1024], 48000, 1));
        playback.paused = true;
        assert_eq!(fill(&mut playback, 48000, 1, 16), vec![0.0; 16]);
        assert_eq!(playback.output_position(48000), Duration::ZERO);
        assert!(!playback.finished);
    }

    #[test]
    fn position_uses_source_rate_and_ignores_output_rate() {
        let mut playback = playback_with(TestSource::new(vec![0.0; 96_000], 48000, 1));
        fill(&mut playback, 48000, 1, 4800);
        assert!(
            (playback.output_position(48000).as_secs_f64() - 0.1).abs() < 1e-9,
            "pos={:?}",
            playback.output_position(48000)
        );
        assert_eq!(
            playback.output_position(48000),
            playback.output_position(999_999)
        );
    }

    #[test]
    fn seek_resets_position_and_primes_source() {
        let samples = (0..96_000).map(|i| i as f32 / 96_000.0).collect();
        let mut playback = playback_with(TestSource::new(samples, 48000, 1));
        fill(&mut playback, 48000, 1, 100);

        playback.try_seek(Duration::from_secs(1)).unwrap();
        assert!((playback.output_position(48000).as_secs_f64() - 1.0).abs() < 1e-9);
        assert_eq!(fill(&mut playback, 48000, 1, 1), vec![0.5]);
    }

    #[test]
    fn stereo_frames_stay_interleaved() {
        let mut playback = playback_with(TestSource::new(
            vec![0.5, -0.5, 1.0, -1.0, 0.25, -0.25],
            48000,
            2,
        ));
        assert_eq!(
            fill(&mut playback, 48000, 2, 3),
            vec![0.5, -0.5, 0.5, -0.5, 1.0, -1.0]
        );
    }

    #[test]
    fn mono_source_is_duplicated_to_both_output_channels() {
        let mut playback = playback_with(TestSource::new(vec![0.5, 0.25, 0.125], 48000, 1));
        assert_eq!(
            fill(&mut playback, 48000, 2, 3),
            vec![0.5, 0.5, 0.5, 0.5, 0.25, 0.25]
        );
    }

    #[test]
    fn partial_frame_tail_is_zeroed() {
        let mut playback = playback_with(TestSource::new(vec![1.0, 1.0], 48000, 2));
        let mut data = vec![1.0; 5];
        playback.fill_output(&mut data, 48000, 2);
        assert_eq!(data, vec![1.0, 1.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn clear_source_resets_state() {
        let mut playback = playback_with(TestSource::new(vec![0.0; 1024], 48000, 1));
        fill(&mut playback, 48000, 1, 10);
        assert!(playback.pos_frames > 0);

        playback.clear_source();
        assert!(playback.source.is_none());
        assert!(playback.finished);
        assert_eq!(playback.pos_frames, 0);
        assert_eq!(playback.resample_frac, 0.0);
        assert!(!playback.next_frame_valid);
        assert_eq!(fill(&mut playback, 48000, 1, 4), vec![0.0; 4]);
    }

    #[test]
    fn seek_without_source_is_noop() {
        let mut playback = Playback::new();
        playback.try_seek(Duration::from_secs(5)).unwrap();
        assert_eq!(playback.pos_frames, 0);
        assert!(playback.finished);
    }

    #[test]
    fn seek_past_end_is_silent() {
        let mut playback = playback_with(TestSource::new(vec![1.0], 48000, 1));
        playback.try_seek(Duration::from_secs(10)).unwrap();
        assert!(playback.finished);
        assert_eq!(playback.output_position(48000), Duration::from_secs(10));
        assert_eq!(fill(&mut playback, 48000, 1, 2), vec![0.0, 0.0]);
    }

    #[test]
    fn zero_output_rate_reports_zero_position() {
        let mut playback = playback_with(TestSource::new(vec![0.0; 1024], 48000, 1));
        fill(&mut playback, 48000, 1, 100);
        assert_eq!(playback.output_position(0), Duration::ZERO);
    }

    #[test]
    fn same_rate_duplicates_first_frame() {
        let mut playback = playback_with(TestSource::new(vec![0.0, 0.5, 1.0], 48000, 1));
        assert_eq!(fill(&mut playback, 48000, 1, 4), vec![0.0, 0.0, 0.5, 0.0]);
    }

    #[test]
    fn downsampling_advances_by_output_step() {
        let samples: Vec<f32> = (0..64).map(|i| i as f32 / 64.0).collect();
        let mut playback = playback_with(TestSource::new(samples, 48000, 1));
        assert_eq!(
            fill(&mut playback, 24000, 1, 3),
            vec![0.0, 1.0 / 64.0, 3.0 / 64.0]
        );
        assert!(!playback.finished);
    }

    #[test]
    fn upsampling_interpolates_between_frames() {
        let mut playback = playback_with(TestSource::new(vec![0.0, 1.0, 2.0], 24000, 1));
        assert_eq!(fill(&mut playback, 48000, 1, 4), vec![0.0, 0.0, 0.0, 0.5]);
    }

    #[test]
    fn zero_output_channels_is_safe() {
        let mut playback = playback_with(TestSource::new(vec![1.0], 48000, 1));
        let mut data: Vec<f32> = Vec::new();
        playback.fill_output(&mut data, 48000, 0);
        assert!(data.is_empty());
    }

    #[test]
    fn unpause_resumes_from_same_position() {
        let mut playback = playback_with(TestSource::new(vec![1.0, 2.0], 48000, 1));
        playback.paused = true;
        assert_eq!(fill(&mut playback, 48000, 1, 2), vec![0.0, 0.0]);
        playback.paused = false;
        assert_eq!(fill(&mut playback, 48000, 1, 2), vec![1.0, 1.0]);
    }

    #[test]
    fn total_duration_defaults_to_none() {
        let source = TestSource::new(vec![], 48000, 1);
        assert_eq!(source.total_duration(), None);
    }

    #[test]
    fn gain_to_volume_zero() {
        assert_eq!(gain_to_volume(0.0), 0.0);
        assert_eq!(gain_to_volume(-1.0), 0.0);
    }

    #[test]
    fn gain_to_volume_max() {
        assert!((gain_to_volume(1.0) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn volume_round_trip() {
        for vol in [0.0, 0.1, 0.5, 0.9, 1.0] {
            let gain = volume_to_gain(vol);
            let back = gain_to_volume(gain);
            assert!((back - vol).abs() < 1e-6, "vol={} back={}", vol, back);
        }
    }

    #[test]
    fn volume_monotonic() {
        let mut prev = gain_to_volume(0.0);
        for g in 0..=100 {
            let v = gain_to_volume(g as f32 / 100.0);
            assert!(v >= prev - 1e-9);
            prev = v;
        }
    }

    #[test]
    fn volume_to_gain_clamps_out_of_range() {
        let one = volume_to_gain(1.0);
        assert_eq!(volume_to_gain(5.0), one);
        assert_eq!(volume_to_gain(999.0), one);
        assert_eq!(volume_to_gain(0.0), 0.0);
        assert_eq!(volume_to_gain(-1.0), 0.0);
        assert_eq!(volume_to_gain(f32::INFINITY), one);
    }

    #[test]
    fn gain_extremes() {
        assert_eq!(volume_to_gain(0.0), 0.0);
        assert!((volume_to_gain(1.0) - 1.0).abs() < 1e-6);
        assert_eq!(gain_to_volume(volume_to_gain(0.0)), 0.0);
        assert!((gain_to_volume(volume_to_gain(1.0)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn seek_target_forward_and_backward() {
        let pos = Duration::from_secs(30);
        assert_eq!(seek_target(pos, 5), Duration::from_secs(35));
        assert_eq!(seek_target(pos, -5), Duration::from_secs(25));
        assert_eq!(seek_target(pos, 0), pos);
    }

    #[test]
    fn seek_target_clamps_at_zero() {
        let pos = Duration::from_secs(3);
        assert_eq!(seek_target(pos, -5), Duration::ZERO);
        assert_eq!(seek_target(Duration::ZERO, -10), Duration::ZERO);
        assert_eq!(seek_target(pos, i64::MIN), Duration::ZERO);
    }

    #[test]
    fn seek_target_saturates_at_duration_max() {
        let pos = Duration::MAX;
        assert_eq!(seek_target(pos, 1), Duration::MAX);
        assert_eq!(seek_target(pos, i64::MAX), Duration::MAX);
        assert_eq!(seek_target(pos, -1), Duration::MAX - Duration::from_secs(1));
    }

    #[test]
    fn errors_are_accumulated_without_duplicates() {
        let mut errors = Vec::new();
        remember_error(&mut errors, "открытие файла".into());
        remember_error(&mut errors, "открытие файла".into());
        remember_error(&mut errors, "перемотка".into());
        assert_eq!(errors, ["открытие файла", "перемотка"]);

        let sink = DecodeErrorSink::default();
        sink.report("декодирование");
        merge_decode_error(&mut errors, &sink);
        assert_eq!(errors, ["открытие файла", "перемотка", "декодирование"]);
        assert_eq!(sink.take(), None);
    }

    #[test]
    fn status_default_is_empty_and_silent() {
        let status = EngineStatus::default();
        assert_eq!(status.position, Duration::ZERO);
        assert!(!status.is_paused);
        assert!(!status.is_empty);
        assert_eq!(status.volume, 0.0);
        assert_eq!(status.error, None);
    }
}
