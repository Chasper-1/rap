use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseEventKind};
use rap_core::{
    queue,
    scanner::{self, Entry},
};
use rap_engine::{
    AudioEngine,
    tokio::{select, time::sleep},
};
use rap_i18n::Strings;
use rap_store::Store;
use rap_store::config::{Action, Config, Key, KeyBindings};

use crate::layout::Layout;

// Интервал тика перерисовки/проверки конца трека.
const TICK: Duration = Duration::from_millis(150);
// Сколько ждём после запуска трека, прежде чем считать его законченным.
const START_GRACE: Duration = Duration::from_secs(2);
// Порог двойного клика мыши.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
// Шаг изменения громкости.
const VOLUME_STEP: f32 = 0.05;
// Шаг перемотки, секунд.
const SEEK_STEP: i64 = 5;

struct Track {
    path: PathBuf,
    duration: Option<Duration>,
    index: usize,
    started: Instant,
}

// Клавиша терминала → ключ из конфига (символы уже нормализованы
// потоком ввода по физической раскладке QWERTY).
pub(crate) fn config_key(code: KeyCode) -> Option<Key> {
    let key = match code {
        KeyCode::Char(c) => Key::char(c),
        KeyCode::Up => Key::named("Up"),
        KeyCode::Down => Key::named("Down"),
        KeyCode::Home => Key::named("Home"),
        KeyCode::End => Key::named("End"),
        KeyCode::Enter => Key::named("Enter"),
        KeyCode::Backspace => Key::named("Backspace"),
        KeyCode::Left => Key::named("Left"),
        KeyCode::Right => Key::named("Right"),
        KeyCode::Esc => Key::named("Esc"),
        KeyCode::Tab => Key::named("Tab"),
        _ => return None,
    };
    Some(key)
}

pub struct App {
    strings: Strings,
    engine: AudioEngine,
    store: Store,
    keys: KeyBindings,
    layout: Layout,
    stack: Vec<PathBuf>,
    entries: Vec<Entry>,
    audio_files: Vec<PathBuf>,
    selected: usize,
    track: Option<Track>,
    paused: bool,
    volume: f32,
    running: bool,
    last_click: Option<(usize, Instant)>,
    // Нефатальная ошибка интерфейса (например, смена папки) — в строке ошибки.
    notice: Option<String>,
    // Ошибка чтения терминала: после завершения её нужно показать в stderr.
    input_error: Option<String>,
    // Дескриптор потока ввода: нужен, чтобы заметить его панику.
    input_thread: Option<std::thread::JoinHandle<()>>,
}

impl App {
    // Собирает приложение. `store` передаётся извне: одно соединение
    // на процесс. Ошибки (не читается папка, нет аудиоустройства)
    // возвращаются наружу — TUI ещё не включён, их можно показать в stderr.
    pub async fn init(
        strings: Strings,
        store: Store,
        root: PathBuf,
        config: Config,
    ) -> anyhow::Result<Self> {
        let entries = scanner::scan_dir(&root)
            .with_context(|| format!("не удалось прочитать папку {}", root.display()))?;
        let audio_files = scanner::audio_list(&entries);

        let volume = store.get_volume().await.unwrap_or(1.0);
        let engine = AudioEngine::new().context("не удалось запустить аудиодвижок")?;
        engine
            .set_volume(volume)
            .await
            .context("не удалось применить громкость")?;

        // Продолжение с места, где остановились в прошлый раз.
        // Трек запускается СРАЗУ в паузе одной командой движка:
        // звук не успевает зазвучать при старте плеера.
        let resume = store.get_resume().await;
        let mut track = None;
        let mut paused = false;
        let mut selected = 0;
        let mut notice = None;
        if let Some((path, pos)) = resume {
            let path_buf = PathBuf::from(&path);
            if path_buf.exists() {
                engine
                    .play_paused(&path, pos)
                    .await
                    .context("не удалось запустить трек на паузе")?;
                paused = true;
                let duration = match probe_duration_blocking(&path_buf).await {
                    Ok(d) => d,
                    Err(e) => {
                        notice = Some(format!(
                            "не удалось определить длительность {}: {e:#}",
                            path_buf.display()
                        ));
                        None
                    }
                };
                // Если файл есть в текущем списке — очередь продолжается с него,
                // иначе — играем одиночно (после него очередь заканчивается).
                let index = audio_files
                    .iter()
                    .position(|p| *p == path_buf)
                    .unwrap_or(audio_files.len());
                if let Some(i) = entries.iter().position(|e| e.path == path_buf) {
                    selected = i;
                }
                track = Some(Track {
                    path: path_buf,
                    duration,
                    index,
                    started: Instant::now(),
                });
            }
        }

        Ok(Self {
            strings,
            engine,
            store,
            keys: config.keys,
            layout: Layout::detect(),
            stack: vec![root],
            entries,
            audio_files,
            selected,
            track,
            paused,
            volume,
            running: true,
            last_click: None,
            notice,
            input_error: None,
            input_thread: None,
        })
    }

    // Все ошибки (команды движка, отрисовка, завершение) возвращаются
    // наружу: main покажет их пользователю и восстановит терминал.
    pub async fn run(&mut self) -> anyhow::Result<()> {
        let reader = crate::input::spawn_event_reader(self.layout);
        let mut rx = reader.rx;
        self.input_thread = Some(reader.thread);
        let mut run_error: Option<String> = None;
        while self.running {
            let event = select! {
                _ = sleep(TICK) => None,
                // None — поток чтения событий умер (терминал закрыт):
                // иначе select раскрутился бы в вечный цикл.
                ev = rx.recv() => {
                    match ev {
                        Some(Ok(ev)) => Some(ev),
                        Some(Err(e)) => {
                            // Причина больше не скрывается: показываем её и
                            // корректно завершаемся с сохранением позиции.
                            self.notice = Some(e.clone());
                            self.input_error = Some(e);
                            self.running = false;
                            None
                        }
                        None => {
                            self.running = false;
                            // Канал закрылся — поток уже закончил работу.
                            // Паника в нём больше не пропадает бесследно.
                            if let Some(thread) = self.input_thread.take()
                                && thread.join().is_err()
                            {
                                let message = "поток чтения терминала завершился паникой";
                                self.notice = Some(message.into());
                                self.input_error = Some(message.into());
                            }
                            break;
                        }
                    }
                },
            };

            // Ошибку цикла запоминаем, но НЕ возвращаем сразу: иначе
            // не сохранится позиция и не прочитаются слоты ошибок.
            if let Some(event) = event
                && let Err(e) = self.handle(event).await
            {
                run_error = Some(format!("{e:#}"));
                break;
            }
            if let Err(e) = self.on_tick().await {
                run_error = Some(format!("{e:#}"));
                break;
            }
            if let Err(e) = self.render() {
                run_error = Some(self.strings.render_error_with(&e.to_string()));
                break;
            }
        }
        // Сохраняем позицию текущего трека при выходе — в т.ч. после ошибки.
        match &self.track {
            Some(t) if !self.engine.is_empty() => {
                self.store
                    .set_resume(&t.path.display().to_string(), self.engine.get_current_pos())
                    .await;
            }
            _ => {
                self.store.clear_resume().await;
            }
        }
        let shutdown_error = match self.engine.shutdown().await {
            Ok(()) => None,
            Err(e) => Some(format!("движок не остановился: {e:#}")),
        };
        self.store.shutdown();
        // Все причины — включая ошибку цикла и слоты, видимые только после
        // shutdown(), — собираются в одно сообщение и уходят в main.
        let error = Self::combined_error([
            run_error,
            shutdown_error,
            self.engine.error(),
            // store.error() читает main через error_handle(): чтобы не
            // печатать одну и ту же причину дважды, здесь его нет.
            self.notice.clone(),
            self.input_error.take(),
        ]);
        match error {
            Some(e) => Err(anyhow!(e)),
            None => Ok(()),
        }
    }

    async fn handle(&mut self, event: Event) -> anyhow::Result<()> {
        match event {
            // Press и Repeat (зажатая клавиша) — оба обрабатываем,
            // отбрасываем только Release
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k.code).await,
            Event::Mouse(m) => self.on_mouse(m.kind, m.row, m.column).await,
            _ => Ok(()),
        }
    }

    async fn on_key(&mut self, code: KeyCode) -> anyhow::Result<()> {
        let Some(key) = config_key(code) else {
            return Ok(());
        };
        let Some(action) = self.keys.action(&key) else {
            return Ok(());
        };
        match action {
            Action::Up => self.selected = self.selected.saturating_sub(1),
            Action::Down => {
                if self.selected + 1 < self.entries.len() {
                    self.selected += 1;
                }
            }
            Action::Home => self.selected = 0,
            Action::End => self.selected = self.entries.len().saturating_sub(1),
            Action::Activate => self.activate_selected().await?,
            Action::Back => self.go_back(),
            Action::SeekBack => self.seek_relative(-SEEK_STEP).await?,
            Action::SeekForward => self.seek_relative(SEEK_STEP).await?,
            Action::Quit => self.running = false,
            Action::TogglePause => self.toggle_pause().await?,
            Action::VolumeUp => self.change_volume(VOLUME_STEP).await?,
            Action::VolumeDown => self.change_volume(-VOLUME_STEP).await?,
        }
        Ok(())
    }

    async fn change_volume(&mut self, delta: f32) -> anyhow::Result<()> {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        self.engine
            .set_volume(self.volume)
            .await
            .context("не удалось изменить громкость")?;
        self.store.set_volume(self.volume).await;
        Ok(())
    }

    async fn seek_relative(&mut self, offset_secs: i64) -> anyhow::Result<()> {
        if self.track.is_none() {
            return Ok(());
        }
        self.engine
            .seek_relative(offset_secs)
            .await
            .context("не удалось перемотать")?;
        Ok(())
    }

    // Перемотка по клику на полоске прогресса: позиция пропорциональна
    // столбцу. Полоска обрамлена '[ ]' — клик считается по внутренней части.
    async fn seek_to_click(&mut self, column: u16, width: u16) -> anyhow::Result<()> {
        let Some(duration) = self.track.as_ref().and_then(|t| t.duration) else {
            return Ok(());
        };
        // Внутренняя часть полоски: без скобок '[ ]'
        if width <= 2 || column == 0 {
            return Ok(());
        }
        let inner = width - 2;
        let pos = column.saturating_sub(1).min(inner) as u32;
        let secs = (pos as f64 / inner as f64 * duration.as_secs_f64()) as u64;
        self.engine
            .seek_to(secs)
            .await
            .context("не удалось перемотать по клику")?;
        Ok(())
    }

    async fn on_mouse(
        &mut self,
        kind: MouseEventKind,
        row: u16,
        column: u16,
    ) -> anyhow::Result<()> {
        match kind {
            MouseEventKind::ScrollUp => self.selected = self.selected.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                if self.selected + 1 < self.entries.len() {
                    self.selected += 1;
                }
            }
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                // Клик по полоске прогресса (последняя строка) — перемотка
                let (w, h) =
                    crossterm::terminal::size().context("не удалось получить размер терминала")?;
                if row == h.saturating_sub(1) {
                    return self.seek_to_click(column, w).await;
                }
                if row == 0 {
                    return Ok(());
                }
                let idx = (row - 1) as usize;
                if idx >= self.entries.len() {
                    return Ok(());
                }
                let now = Instant::now();
                let is_double =
                    matches!(self.last_click, Some((i, t)) if i == idx && now - t < DOUBLE_CLICK);
                self.last_click = Some((idx, now));
                self.selected = idx;
                if is_double {
                    return self.activate_selected().await;
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn activate_selected(&mut self) -> anyhow::Result<()> {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return Ok(());
        };
        if entry.is_dir {
            self.stack.push(entry.path);
            self.rescan();
        } else if let Some(idx) = self.audio_files.iter().position(|p| *p == entry.path) {
            self.play_at(idx).await?;
        }
        Ok(())
    }

    fn go_back(&mut self) {
        if self.stack.len() <= 1 {
            self.running = false;
            return;
        }
        self.stack.pop();
        self.rescan();
    }

    fn rescan_error(dir: &Path, e: &std::io::Error) -> String {
        format!("не удалось прочитать папку {}: {e}", dir.display())
    }

    // Показываем все ошибки сразу: постоянная ошибка БД или движка не
    // должна перекрывать свежую ошибку смены папки/определения длительности.
    fn combined_error(errors: impl IntoIterator<Item = Option<String>>) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for message in errors.into_iter().flatten() {
            if !parts.contains(&message) {
                parts.push(message);
            }
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    // Смена папки. Если скан упал (папку снесли извне) — оставляем
    // предыдущее содержимое и показываем причину в строке ошибки.
    fn rescan(&mut self) {
        let Some(dir) = self.stack.last().cloned() else {
            return;
        };
        match scanner::scan_dir(&dir) {
            Ok(entries) => {
                self.entries = entries;
                self.audio_files = scanner::audio_list(&self.entries);
                self.notice = None;
            }
            Err(e) => {
                self.notice = Some(Self::rescan_error(&dir, &e));
            }
        }
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    async fn toggle_pause(&mut self) -> anyhow::Result<()> {
        if self.track.is_none() {
            return Ok(());
        }
        if self.paused {
            self.engine
                .resume()
                .await
                .context("не удалось продолжить")?;
        } else {
            self.engine
                .pause()
                .await
                .context("не удалось поставить на паузу")?;
        }
        self.paused = !self.paused;
        Ok(())
    }

    async fn play_at(&mut self, idx: usize) -> anyhow::Result<()> {
        let Some(path) = self.audio_files.get(idx).cloned() else {
            return Ok(());
        };
        let path_str = path.to_string_lossy().into_owned();
        self.engine
            .play(&path_str)
            .await
            .context("не удалось запустить трек")?;

        let duration = match probe_duration_blocking(&path).await {
            Ok(d) => d,
            Err(e) => {
                self.notice = Some(format!(
                    "не удалось определить длительность {}: {e:#}",
                    path.display()
                ));
                None
            }
        };
        self.track = Some(Track {
            path,
            duration,
            index: idx,
            started: Instant::now(),
        });
        self.paused = false;
        self.select_entry_of_current();
        Ok(())
    }

    // Авто-переход на следующий файл после окончания текущего.
    async fn on_tick(&mut self) -> anyhow::Result<()> {
        let Some(track) = self.track.as_ref() else {
            return Ok(());
        };
        if !self.engine.is_empty() {
            return Ok(());
        }
        // Движок может быть "пустым" первые мгновения после play, пока грузится файл
        if track.started.elapsed() < START_GRACE {
            return Ok(());
        }
        let next = queue::next_index(self.audio_files.len(), track.index);
        if let Some(next) = next {
            self.play_at(next).await?;
        } else {
            // Очередь завершилась — в следующий раз начинаем с нуля
            self.track = None;
            self.paused = false;
            self.store.clear_resume().await;
        }
        Ok(())
    }

    // Подсвечивает в списке файл, который сейчас играет.
    fn select_entry_of_current(&mut self) {
        let Some(track) = &self.track else {
            return;
        };
        if let Some(i) = self.entries.iter().position(|e| e.path == track.path) {
            self.selected = i;
        }
    }

    fn render(&self) -> anyhow::Result<()> {
        let stdout = io::stdout();
        let mut out = stdout.lock();

        let Some(current) = self.stack.last() else {
            return Err(anyhow!("текущей папки нет"));
        };
        let path = current.display().to_string();
        let (track_name, paused, progress, cur_secs, duration_secs) = match &self.track {
            Some(t) => {
                let name = t.path.file_name().map(|n| n.to_string_lossy().into_owned());
                let progress = match t.duration {
                    Some(dur) if !dur.is_zero() => {
                        self.engine.get_current_pos() as f32 / dur.as_secs_f32()
                    }
                    _ => 0.0,
                };
                (
                    name,
                    self.paused,
                    progress,
                    self.engine.get_current_pos(),
                    t.duration.map(|d| d.as_secs()),
                )
            }
            None => (None, false, 0.0, 0, None),
        };

        // Все причины видны одновременно; строки дубли не повторяем.
        let error =
            Self::combined_error([self.engine.error(), self.store.error(), self.notice.clone()]);
        let state = crate::ui::RenderState {
            path: &path,
            entries: &self.entries,
            selected: self.selected,
            track_name: track_name.as_deref(),
            paused,
            progress,
            volume: self.volume,
            cur_secs,
            duration_secs,
            error: error.as_deref(),
        };
        let size = crossterm::terminal::size().context("не удалось получить размер терминала")?;
        crate::ui::render(&mut out, &self.strings, &state, size).map_err(anyhow::Error::from)
    }
}

// Длительность трека: файл читается синхронно — выносим в блокирующий поток.
// Сбой самой задачи — ошибка, а не тихий возврат «длительность неизвестна».
async fn probe_duration_blocking(path: &Path) -> anyhow::Result<Option<Duration>> {
    let path = path.to_owned();
    rap_engine::tokio::task::spawn_blocking(move || rap_engine::probe_duration_result(&path))
        .await
        .context("задача определения длительности завершилась ошибкой")?
        .context("не удалось определить длительность трека")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_key_maps_navigation_codes() {
        let pairs = [
            (KeyCode::Up, "Up"),
            (KeyCode::Down, "Down"),
            (KeyCode::Home, "Home"),
            (KeyCode::End, "End"),
            (KeyCode::Enter, "Enter"),
            (KeyCode::Backspace, "Backspace"),
            (KeyCode::Left, "Left"),
            (KeyCode::Right, "Right"),
            (KeyCode::Esc, "Esc"),
            (KeyCode::Tab, "Tab"),
        ];
        for (code, name) in pairs {
            assert_eq!(config_key(code), Some(Key::named(name)), "{code:?}");
        }
    }

    #[test]
    fn config_key_maps_characters() {
        assert_eq!(config_key(KeyCode::Char('q')), Some(Key::char('q')));
        assert_eq!(config_key(KeyCode::Char(' ')), Some(Key::char(' ')));
        assert_eq!(config_key(KeyCode::Char('ж')), Some(Key::char('ж')));
    }

    #[test]
    fn config_key_ignores_unbound_codes() {
        assert_eq!(config_key(KeyCode::F(1)), None);
        assert_eq!(config_key(KeyCode::Insert), None);
        assert_eq!(config_key(KeyCode::Delete), None);
        assert_eq!(config_key(KeyCode::Null), None);
    }

    #[test]
    fn combined_error_keeps_every_reason() {
        let all = App::combined_error([
            Some("движок".into()),
            Some("база".into()),
            Some("папка".into()),
            Some("ввод".into()),
            None,
        ])
        .expect("ошибки должны быть видны");
        for part in ["движок", "база", "папка", "ввод"] {
            assert!(all.contains(part), "{all}");
        }
        assert_eq!(
            App::combined_error([Some("одинаково".into()), Some("одинаково".into()), None]),
            Some("одинаково".into())
        );
        assert_eq!(App::combined_error([None, None]), None);
    }

    #[test]
    fn rescan_error_keeps_directory_and_reason() {
        let dir = Path::new("/tmp/rap gone");
        let e = std::io::Error::new(std::io::ErrorKind::NotFound, "нет папки");
        let message = App::rescan_error(dir, &e);
        assert!(message.contains("/tmp/rap gone"), "{message}");
        assert!(message.contains("нет папки"), "{message}");
    }
}
