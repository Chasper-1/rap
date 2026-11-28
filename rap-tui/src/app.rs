use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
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

// Падает с понятным сообщением, если движок не принял команду
// (интерфейс мёртв — продолжать работу нельзя).
fn or_die(res: anyhow::Result<()>, what: &str) {
    res.unwrap_or_else(|e| panic!("{what}: {e}"));
}

// Клавиша терминала → ключ из конфига (символы уже нормализованы
// потоком ввода по физической раскладке QWERTY).
fn config_key(code: KeyCode) -> Option<Key> {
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
        or_die(
            engine.set_volume(volume).await,
            "не удалось применить громкость",
        );

        // Продолжение с места, где остановились в прошлый раз.
        // Трек запускается СРАЗУ в паузе одной командой движка:
        // звук не успевает зазвучать при старте плеера.
        let resume = store.get_resume().await;
        let mut track = None;
        let mut paused = false;
        let mut selected = 0;
        if let Some((path, pos)) = resume {
            let path_buf = PathBuf::from(&path);
            if path_buf.exists() {
                or_die(
                    engine.play_paused(&path, pos).await,
                    "не удалось запустить трек на паузе",
                );
                paused = true;
                let duration = probe_duration_blocking(&path_buf).await;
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
        })
    }

    pub async fn run(&mut self) {
        let mut rx = crate::input::spawn_event_reader(self.layout);
        while self.running {
            let event = select! {
                _ = sleep(TICK) => None,
                // None — поток чтения событий умер (терминал закрыт):
                // иначе select раскрутился бы в вечный цикл.
                ev = rx.recv() => {
                    match ev {
                        Some(ev) => Some(ev),
                        None => {
                            self.running = false;
                            break;
                        }
                    }
                },
            };

            if let Some(event) = event {
                self.handle(event).await;
            }
            self.on_tick().await;
            if let Err(e) = self.render() {
                panic!("{}: {e}", self.strings.render_error);
            }
        }
        // Сохраняем позицию текущего трека при выходе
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
        or_die(self.engine.shutdown().await, "движок не остановился");
        self.store.shutdown();
    }

    async fn handle(&mut self, event: Event) {
        match event {
            // Press и Repeat (зажатая клавиша) — оба обрабатываем,
            // отбрасываем только Release
            Event::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k.code).await,
            Event::Mouse(m) => self.on_mouse(m.kind, m.row, m.column).await,
            _ => {}
        }
    }

    async fn on_key(&mut self, code: KeyCode) {
        let Some(key) = config_key(code) else {
            return;
        };
        let Some(action) = self.keys.action(&key) else {
            return;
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
            Action::Activate => self.activate_selected().await,
            Action::Back => self.go_back(),
            Action::SeekBack => self.seek_relative(-SEEK_STEP).await,
            Action::SeekForward => self.seek_relative(SEEK_STEP).await,
            Action::Quit => self.running = false,
            Action::TogglePause => self.toggle_pause().await,
            Action::VolumeUp => self.change_volume(VOLUME_STEP).await,
            Action::VolumeDown => self.change_volume(-VOLUME_STEP).await,
        }
    }

    async fn change_volume(&mut self, delta: f32) {
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        or_die(
            self.engine.set_volume(self.volume).await,
            "не удалось изменить громкость",
        );
        self.store.set_volume(self.volume).await;
    }

    async fn seek_relative(&mut self, offset_secs: i64) {
        if self.track.is_none() {
            return;
        }
        or_die(
            self.engine.seek_relative(offset_secs).await,
            "не удалось перемотать",
        );
    }

    // Перемотка по клику на полоске прогресса: позиция пропорциональна
    // столбцу. Полоска обрамлена '[ ]' — клик считается по внутренней части.
    async fn seek_to_click(&mut self, column: u16, width: u16) {
        let Some(duration) = self.track.as_ref().and_then(|t| t.duration) else {
            return;
        };
        // Внутренняя часть полоски: без скобок '[ ]'
        if width <= 2 || column == 0 {
            return;
        }
        let inner = width - 2;
        let pos = column.saturating_sub(1).min(inner) as u32;
        let secs = (pos as f64 / inner as f64 * duration.as_secs_f64()) as u64;
        or_die(
            self.engine.seek_to(secs).await,
            "не удалось перемотать по клику",
        );
    }

    async fn on_mouse(&mut self, kind: MouseEventKind, row: u16, column: u16) {
        match kind {
            MouseEventKind::ScrollUp => self.selected = self.selected.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                if self.selected + 1 < self.entries.len() {
                    self.selected += 1;
                }
            }
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                // Клик по полоске прогресса (последняя строка) — перемотка
                let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
                if row == h.saturating_sub(1) {
                    self.seek_to_click(column, w).await;
                    return;
                }
                if row == 0 {
                    return;
                }
                let idx = (row - 1) as usize;
                if idx >= self.entries.len() {
                    return;
                }
                let now = Instant::now();
                let is_double =
                    matches!(self.last_click, Some((i, t)) if i == idx && now - t < DOUBLE_CLICK);
                self.last_click = Some((idx, now));
                self.selected = idx;
                if is_double {
                    self.activate_selected().await;
                }
            }
            _ => {}
        }
    }

    async fn activate_selected(&mut self) {
        let Some(entry) = self.entries.get(self.selected).cloned() else {
            return;
        };
        if entry.is_dir {
            self.stack.push(entry.path);
            self.rescan();
        } else if let Some(idx) = self.audio_files.iter().position(|p| *p == entry.path) {
            self.play_at(idx).await;
        }
    }

    fn go_back(&mut self) {
        if self.stack.len() <= 1 {
            self.running = false;
            return;
        }
        self.stack.pop();
        self.rescan();
    }

    // Смена папки. Если скан упал (папку снесли извне) — возвращаемся
    // к предыдущему содержимому вместо паники.
    fn rescan(&mut self) {
        let dir = self.stack.last().expect("stack не пуст").clone();
        if let Ok(entries) = scanner::scan_dir(&dir) {
            self.entries = entries;
            self.audio_files = scanner::audio_list(&self.entries);
        }
        self.selected = self.selected.min(self.entries.len().saturating_sub(1));
    }

    async fn toggle_pause(&mut self) {
        if self.track.is_none() {
            return;
        }
        if self.paused {
            or_die(self.engine.resume().await, "не удалось продолжить");
        } else {
            or_die(self.engine.pause().await, "не удалось поставить на паузу");
        }
        self.paused = !self.paused;
    }

    async fn play_at(&mut self, idx: usize) {
        let Some(path) = self.audio_files.get(idx).cloned() else {
            return;
        };
        let path_str = path.to_string_lossy().into_owned();
        or_die(
            self.engine.play(&path_str).await,
            "не удалось запустить трек",
        );

        let duration = probe_duration_blocking(&path).await;
        self.track = Some(Track {
            path,
            duration,
            index: idx,
            started: Instant::now(),
        });
        self.paused = false;
        self.select_entry_of_current();
    }

    // Авто-переход на следующий файл после окончания текущего.
    async fn on_tick(&mut self) {
        let Some(track) = self.track.as_ref() else {
            return;
        };
        if !self.engine.is_empty() {
            return;
        }
        // Движок может быть "пустым" первые мгновения после play, пока грузится файл
        if track.started.elapsed() < START_GRACE {
            return;
        }
        match queue::next_index(self.audio_files.len(), track.index) {
            Some(next) => self.play_at(next).await,
            None => {
                // Очередь завершилась — в следующий раз начинаем с нуля
                self.track = None;
                self.paused = false;
                self.store.clear_resume().await;
            }
        }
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

    fn render(&mut self) -> io::Result<()> {
        let stdout = io::stdout();
        let mut out = stdout.lock();

        let path = self
            .stack
            .last()
            .expect("stack не пуст")
            .display()
            .to_string();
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

        let engine_error = self.engine.error();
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
            error: engine_error.as_deref(),
        };
        crate::ui::render(&mut out, &self.strings, &state)
    }
}

// Длительность трека: файл читается синхронно — выносим в блокирующий поток.
async fn probe_duration_blocking(path: &Path) -> Option<Duration> {
    let path = path.to_owned();
    rap_engine::tokio::task::spawn_blocking(move || rap_engine::probe_duration(&path))
        .await
        .ok()
        .flatten()
}
