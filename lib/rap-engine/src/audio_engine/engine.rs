use super::commands::AudioCmd;
use super::error_sink::DecodeErrorSink;
use super::source_factory;
use super::status::EngineStatus;

use anyhow::{Context, anyhow};
use std::num::NonZero;
use std::time::Duration;
use tokio::sync::{mpsc as tokio_mpsc, watch};

use rodio::Player;
use rodio::cpal::traits::HostTrait;
use rodio::stream::DeviceSinkBuilder;

// Длительность плавного изменения громкости (фейд-вход/выход).
const FADE: Duration = Duration::from_millis(40);
// Число шагов фейда.
const FADE_STEPS: u32 = 12;

// Плавно (но быстро) меняет громкость плеера от текущей к `target`.
// Вызывается только из потока движка.
async fn fade_to(player: &Player, target: f32) {
    let from = player.volume();
    if (from - target).abs() < 1e-4 {
        return;
    }
    for i in 1..=FADE_STEPS {
        let t = i as f32 / FADE_STEPS as f32;
        player.set_volume(from + (target - from) * t);
        tokio::time::sleep(FADE / FADE_STEPS).await;
    }
    player.set_volume(target);
}

// Цель относительной перемотки: от текущей позиции с насыщением по нулю.
fn seek_target(current: Duration, offset: i64) -> Duration {
    if offset >= 0 {
        current.saturating_add(Duration::from_secs(offset as u64))
    } else {
        current.saturating_sub(Duration::from_secs(offset.unsigned_abs()))
    }
}

// Запоминаем каждую причину один раз: успешная команда громкости/паузы
// не должна стирать ошибку декодирования, а повторный опрос — дублировать её.
fn remember_error(errors: &mut Vec<String>, message: String) {
    if !errors.contains(&message) {
        errors.push(message);
    }
}

// Публикует статус со всеми накопленными причинами.
fn publish_status(
    status_tx: &watch::Sender<EngineStatus>,
    player: &Player,
    errors: &[String],
) -> anyhow::Result<()> {
    status_tx
        .send(EngineStatus {
            position: player.get_pos(),
            is_paused: player.is_paused(),
            volume: player.volume(),
            is_empty: player.empty(),
            error: (!errors.is_empty()).then(|| errors.join("; ")),
        })
        .map_err(|_| anyhow!("получатель статуса закрыт"))
}

// Забираем ошибку декодирования и добавляем к уже накопленным, а не
// перезаписываем предыдущую (иначе теряется причина seeks/открытия файла).
fn merge_decode_error(errors: &mut Vec<String>, sink: &DecodeErrorSink) {
    if let Some(message) = sink.take() {
        remember_error(errors, message);
    }
}

// Цикл обработки команд движка. Нефатальные ошибки (файл, seek) пишутся
// в статус и не прерывают цикл. Цикл умирает только если закрыт канал
// статуса или интерфейс — continuing в таком состоянии невозможно.
async fn engine_loop(
    mut cmd_rx: tokio_mpsc::Receiver<AudioCmd>,
    status_tx: watch::Sender<EngineStatus>,
    mut shutdown_rx: watch::Receiver<bool>,
    player: Player,
) -> anyhow::Result<()> {
    // Громкость, которую выставил пользователь: после фейдов
    // плеер возвращается именно к ней.
    let mut target_gain: f32 = 1.0;
    let mut errors: Vec<String> = Vec::new();
    // Каждый новый трек получает чистый слот ошибок декодирования.
    let mut decode_errors = DecodeErrorSink::default();

    // Таймер статуса живёт вне select: в отличие от sleep(), который
    // пересоздаётся на каждой команде, interval срабатывает строго
    // каждые 50 мс даже при плотном потоке команд (зажатая клавиша).
    let mut status_timer = tokio::time::interval(Duration::from_millis(50));

    loop {
        tokio::select! {
            // Команды от UI
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    AudioCmd::Play { path, channels } => {
                        decode_errors = DecodeErrorSink::default();
                        match source_factory::open_source_with_errors(
                            &path,
                            channels,
                            decode_errors.clone(),
                        )
                        .await
                        {
                            Ok(src) => {
                                // Сначала плавно гасим старый трек, чтобы не было щелчка
                                fade_to(&player, 0.0).await;
                                player.stop();
                                player.append(src);
                                player.play();
                                // И плавно поднимаем громкость нового трека
                                fade_to(&player, target_gain).await;
                                // Новый трек начинается с чистого слота.
                                errors.clear();
                            }
                            Err(e) => remember_error(&mut errors, format!("{e:#}")),
                        }
                    }
                    AudioCmd::PlayPaused { path, channels, seek_secs } => {
                        decode_errors = DecodeErrorSink::default();
                        match source_factory::open_source_with_errors(
                            &path,
                            channels,
                            decode_errors.clone(),
                        )
                        .await
                        {
                            Ok(src) => {
                                fade_to(&player, 0.0).await;
                                // Пауза ставится ДО добавления источника: трек
                                // добавляется уже в паузе и не успевает зазвучать.
                                player.pause();
                                player.stop();
                                player.append(src);
                                // Это новый трек: старые причины к нему не относятся.
                                errors.clear();
                                if seek_secs > 0
                                    && let Err(e) = player
                                        .try_seek(Duration::from_secs(seek_secs))
                                        .context("не удалось перемотать на старте")
                                {
                                    remember_error(&mut errors, format!("{e:#}"));
                                }
                            }
                            Err(e) => remember_error(&mut errors, format!("{e:#}")),
                        }
                    }
                    AudioCmd::Stop => {
                        fade_to(&player, 0.0).await;
                        player.stop();
                        decode_errors = DecodeErrorSink::default();
                        errors.clear();
                    }
                    // Успешные Pause/Resume/Volume не «исправляют» уже
                    // показанную ошибку декодирования — оставляем её.
                    AudioCmd::Pause => {
                        fade_to(&player, 0.0).await;
                        player.pause();
                    }
                    AudioCmd::Resume => {
                        player.play();
                        fade_to(&player, target_gain).await;
                    }
                    AudioCmd::Volume(v) => {
                        target_gain = v;
                        player.set_volume(v);
                    }
                    AudioCmd::Seek(d) => {
                        // Плохая перемотка не убивает цикл: ошибка уходит в статус.
                        if let Err(e) = player.try_seek(d).context("не удалось перемотать") {
                            remember_error(&mut errors, format!("{e:#}"));
                        }
                    }
                    AudioCmd::SeekRelative(offset) => {
                        // Считаем от реальной позиции плеера в его же потоке:
                        // при зажатой клавише повторные сдвиги не «застревают»
                        // на устаревшей позиции из статуса.
                        let target = seek_target(player.get_pos(), offset);
                        if let Err(e) = player.try_seek(target).context("не удалось перемотать") {
                            remember_error(&mut errors, format!("{e:#}"));
                        }
                    }
                }
                // Сразу публикуем новый статус, не дожидаясь тика.
                merge_decode_error(&mut errors, &decode_errors);
                publish_status(&status_tx, &player, &errors)?;
            }
            // Сигнал завершения
            Ok(()) = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    player.stop();
                    break;
                }
            }
            // Периодическое обновление статуса (50 мс — полоска
            // прогресса движется плавно, в т.ч. при зажатой перемотке)
            _ = status_timer.tick() => {
                merge_decode_error(&mut errors, &decode_errors);
                publish_status(&status_tx, &player, &errors)?;
            }
        }
    }
    // Даём время на освобождение аудиоустройства
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}

pub struct AudioEngine {
    cmd_tx: tokio_mpsc::Sender<AudioCmd>,
    status_rx: watch::Receiver<EngineStatus>,
    shutdown_tx: watch::Sender<bool>,
    task_handle: Option<tokio::task::JoinHandle<()>>,
}

impl AudioEngine {
    // Создаёт движок. Ошибки устройства/аудиовыхода возвращаются наружу,
    // а не паникуют: вызывающий может показать их пользователю.
    // Открытие аудиоустройства — блокирующая операция, поэтому оно
    // выполняется синхронно здесь, а не внутри задачи.
    pub fn new() -> anyhow::Result<Self> {
        let (cmd_tx, cmd_rx) = tokio_mpsc::channel::<AudioCmd>(64);
        let (status_tx, status_rx) = watch::channel(EngineStatus::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let host = rodio::cpal::default_host();
        let device = host
            .default_output_device()
            .context("аудиоустройство вывода не найдено")?;

        let mut stream = DeviceSinkBuilder::from_device(device)
            .context("не удалось создать конструктор аудиопотока")?
            .with_sample_rate(NonZero::new(48000).unwrap())
            .open_sink_or_fallback()
            .map_err(|e| anyhow!("не удалось открыть аудиовыход: {e}"))?;

        stream.log_on_drop(false);

        let player = Player::connect_new(stream.mixer());

        let fatal_tx = status_tx.clone();
        let task_handle = tokio::spawn(async move {
            if let Err(e) = engine_loop(cmd_rx, status_tx, shutdown_rx, player).await {
                // Фатальная ошибка тоже должна быть видна интерфейсу.
                fatal_tx.send_modify(|status| {
                    status.error = Some(format!("движок остановлен: {e:#}"));
                });
            }
            // stream удерживается задачей; умирает вместе с ней
            drop(stream);
        });

        Ok(Self {
            cmd_tx,
            status_rx,
            shutdown_tx,
            task_handle: Some(task_handle),
        })
    }

    // --- ПУБЛИЧНЫЕ МЕТОДЫ ---

    pub async fn play(&self, path: &str) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Play {
                path: path.to_string(),
                channels: 2,
            })
            .await
            .map_err(|_| anyhow!("движок не принял команду play"))
    }

    pub async fn stop(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Stop)
            .await
            .map_err(|_| anyhow!("движок не принял команду stop"))
    }

    // Запуск трека сразу на паузе (для продолжения с сохранённой позиции).
    pub async fn play_paused(&self, path: &str, seek_secs: u64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::PlayPaused {
                path: path.to_string(),
                channels: 2,
                seek_secs,
            })
            .await
            .map_err(|_| anyhow!("движок не принял команду play_paused"))
    }

    pub async fn pause(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Pause)
            .await
            .map_err(|_| anyhow!("движок не принял команду pause"))
    }

    pub async fn resume(&self) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Resume)
            .await
            .map_err(|_| anyhow!("движок не принял команду resume"))
    }

    pub fn is_paused(&self) -> bool {
        self.status_rx.borrow().is_paused
    }
    pub fn is_empty(&self) -> bool {
        self.status_rx.borrow().is_empty
    }
    pub fn get_current_pos(&self) -> u64 {
        self.status_rx.borrow().position.as_secs()
    }

    pub fn get_volume(&self) -> f32 {
        gain_to_volume(self.status_rx.borrow().volume)
    }

    // Нефатальная ошибка последней команды (или фатальная ошибка цикла).
    pub fn error(&self) -> Option<String> {
        self.status_rx.borrow().error.clone()
    }

    pub async fn set_volume(&self, vol: f32) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Volume(volume_to_gain(vol)))
            .await
            .map_err(|_| anyhow!("движок не принял команду set_volume"))
    }

    pub async fn seek_to(&self, seconds: u64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::Seek(Duration::from_secs(seconds)))
            .await
            .map_err(|_| anyhow!("движок не принял команду seek_to"))
    }

    pub async fn seek_relative(&self, offset_secs: i64) -> anyhow::Result<()> {
        self.cmd_tx
            .send(AudioCmd::SeekRelative(offset_secs))
            .await
            .map_err(|_| anyhow!("движок не принял команду seek_relative"))
    }

    // Сигнализирует движку о завершении работы и ждёт его остановки.
    pub async fn shutdown(&mut self) -> anyhow::Result<()> {
        self.shutdown_tx
            .send(true)
            .map_err(|_| anyhow!("движок уже остановлен"))?;
        if let Some(handle) = self.task_handle.take() {
            tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .map_err(|_| anyhow!("движок не остановился за 2 секунды"))??;
        }
        Ok(())
    }
}

// Конвертирует gain (0..1 у rodio) в «человеческий» уровень громкости 0..1.
pub fn gain_to_volume(gain: f32) -> f32 {
    if gain <= 0.0 {
        return 0.0;
    }
    (f32::ln(gain * (f32::exp(5.0) - 1.0) + 1.0) / 5.0).clamp(0.0, 1.0)
}

// Конвертирует «человеческий» уровень громкости 0..1 в gain для rodio.
pub fn volume_to_gain(vol: f32) -> f32 {
    let v = vol.clamp(0.0, 1.0);
    (f32::exp(v * 5.0) - 1.0) / (f32::exp(5.0) - 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    // Вход вне 0..1 зажимается, а не выдаёт ерунду.
    #[test]
    fn volume_to_gain_clamps_out_of_range() {
        let one = volume_to_gain(1.0);
        assert_eq!(volume_to_gain(5.0), one);
        assert_eq!(volume_to_gain(999.0), one);
        assert_eq!(volume_to_gain(0.0), 0.0);
        assert_eq!(volume_to_gain(-1.0), 0.0);
        assert_eq!(volume_to_gain(f32::INFINITY), one);
    }

    // Крайние цели должны быть достижимы точно: 0% и 100% громкости UI
    // обязаны давать 0 и 1 gain, иначе «выключить» звук не получится.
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

        // Ошибка декодирования не стирает предыдущие причины.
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
