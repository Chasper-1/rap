//! Асинхронное хранилище настроек на SQLite.
//!
//! Соединение с БД живёт в отдельном потоке-воркере: запросы приходят
//! по каналу (tokio mpsc), ответы — через oneshot. Мутексы не нужны:
//! sqlite трогается только из своего потока, сериализация — самим каналом.
//! Интерфейс наружу — обычный async API.
//!
//! Файл БД: `$XDG_DATA_HOME/rap/rap.db` (по умолчанию `~/.local/share/rap/rap.db`).

pub mod config;
pub mod core;
pub mod library;

use anyhow::{Context, bail};
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

// Ключи настроек в БД.
const KEY_VOLUME: &str = "volume";
const KEY_LANG: &str = "lang";
const KEY_RESUME_PATH: &str = "resume_path";
const KEY_RESUME_POS: &str = "resume_pos";

enum Cmd {
    GetVolume(oneshot::Sender<Option<f32>>),
    SetVolume(f32),
    GetLang(oneshot::Sender<Option<String>>),
    SetLang(String),
    GetResume(oneshot::Sender<Option<(String, u64)>>),
    SetResume(String, u64),
    ClearResume,
    IndexDir {
        path: PathBuf,
        response: oneshot::Sender<anyhow::Result<usize>>,
    },
    ListTracks(oneshot::Sender<anyhow::Result<Vec<core::TrackRow>>>),
}

// Ошибка потока-воркера: вместо паники сохраняется здесь и доступна
// приложению (TUI показывает её в строке ошибки).
#[derive(Clone, Default)]
pub struct WorkerError(Arc<Mutex<Option<String>>>);

impl WorkerError {
    fn set(&self, message: String) {
        // Даже отравленный мутекс не должен спрятать причину ошибки.
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(message);
    }

    pub fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
    }
}

// Асинхронный доступ к настройкам.
pub struct Store {
    tx: Option<mpsc::UnboundedSender<Cmd>>,
    worker: Option<std::thread::JoinHandle<()>>,
    error: WorkerError,
}

impl Store {
    // Открывает БД в стандартном месте (XDG) и запускает воркер.
    // При любой ошибке возвращает «пустое» хранилище: все методы
    // безопасно ничего не делают, причина доступна через `Store::error()`.
    pub fn open() -> Self {
        Self::open_at(&default_db_path())
    }

    // Открывает БД по конкретному пути (используется в тестах).
    pub fn open_at(path: &Path) -> Self {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        if let Err(e) = std::fs::create_dir_all(dir) {
            let error = WorkerError::default();
            error.set(format!("не удалось создать папку {}: {e}", dir.display()));
            return Self {
                tx: None,
                worker: None,
                error,
            };
        }
        let conn = match core::open(path) {
            Ok(c) => c,
            Err(e) => {
                let error = WorkerError::default();
                error.set(format!("не удалось открыть БД {}: {e:#}", path.display()));
                return Self {
                    tx: None,
                    worker: None,
                    error,
                };
            }
        };

        let (tx, rx) = mpsc::unbounded_channel::<Cmd>();
        let error = WorkerError::default();
        let worker_error = error.clone();
        let worker = std::thread::spawn(move || {
            if let Err(e) = worker(rx, conn) {
                worker_error.set(format!("воркер хранилища остановлен: {e:#}"));
            }
        });
        Self {
            tx: Some(tx),
            worker: Some(worker),
            error,
        }
    }

    // Ошибка БД/воркера, если она была. Доступна даже после shutdown().
    pub fn error(&self) -> Option<String> {
        self.error.get()
    }

    // Ссылка на слот ошибки: нужен, чтобы main мог прочитать причину
    // даже если Store был перемещён в App или приложение вышло раньше.
    pub fn error_handle(&self) -> WorkerError {
        self.error.clone()
    }

    // Закрывает канал и дожидается завершения воркера.
    pub fn shutdown(&mut self) {
        self.tx = None;
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            // Обычные ошибки БД воркер сохраняет сам, но паника внутри него
            // видна только через join — и её нельзя проглотить.
            self.error.set("воркер хранилища завершился паникой".into());
        }
    }

    pub async fn get_volume(&self) -> Option<f32> {
        let (tx, rx) = oneshot::channel();
        if self.send(Cmd::GetVolume(tx)) {
            rx.await.ok().flatten()
        } else {
            None
        }
    }

    pub async fn set_volume(&self, volume: f32) {
        self.send(Cmd::SetVolume(volume.clamp(0.0, 1.0)));
    }

    pub async fn get_lang(&self) -> Option<String> {
        let (tx, rx) = oneshot::channel();
        if self.send(Cmd::GetLang(tx)) {
            rx.await.ok().flatten()
        } else {
            None
        }
    }

    pub async fn set_lang(&self, lang: &str) {
        self.send(Cmd::SetLang(lang.to_string()));
    }

    // Сохранённая позиция воспроизведения: (путь к файлу, секунда).
    pub async fn get_resume(&self) -> Option<(String, u64)> {
        let (tx, rx) = oneshot::channel();
        if self.send(Cmd::GetResume(tx)) {
            rx.await.ok().flatten()
        } else {
            None
        }
    }

    pub async fn set_resume(&self, path: &str, pos_secs: u64) {
        self.send(Cmd::SetResume(path.to_string(), pos_secs));
    }

    pub async fn clear_resume(&self) {
        self.send(Cmd::ClearResume);
    }

    // Рекурсивно индексирует папку, возвращая число найденных файлов.
    pub async fn index_dir(&self, path: &Path) -> anyhow::Result<usize> {
        let (tx, rx) = oneshot::channel();
        if !self.send(Cmd::IndexDir {
            path: path.to_path_buf(),
            response: tx,
        }) {
            bail!("хранилище недоступно");
        }
        rx.await.context("воркер хранилища закрылся")?
    }

    // Все записи библиотеки.
    pub async fn list_tracks(&self) -> anyhow::Result<Vec<core::TrackRow>> {
        let (tx, rx) = oneshot::channel();
        if !self.send(Cmd::ListTracks(tx)) {
            bail!("хранилище недоступно");
        }
        rx.await.context("воркер хранилища закрылся")?
    }

    fn send(&self, cmd: Cmd) -> bool {
        match &self.tx {
            Some(tx) => tx.send(cmd).is_ok(),
            None => false,
        }
    }
}

// Поток-воркер: единственный владелец соединения.
//
// Ошибки БД прокидываются наверх (`?`), поток завершается, а поток запуска
// сохраняет причину в `WorkerError`. Ошибка отправки ответа означает лишь,
// что конкретный вызывающий уже не ждёт результата: остальные клиенты
// должны продолжать работать, поэтому воркер не выходит.
fn worker(mut rx: mpsc::UnboundedReceiver<Cmd>, conn: Connection) -> rusqlite::Result<()> {
    while let Some(cmd) = rx.blocking_recv() {
        match cmd {
            Cmd::GetVolume(tx) => {
                let value = core::get(&conn, KEY_VOLUME)?
                    .and_then(|s| s.parse::<f32>().ok())
                    .map(|v| v.clamp(0.0, 1.0));
                // Клиент мог отменить запрос — воркер продолжает работать.
                let _ = tx.send(value);
            }
            Cmd::SetVolume(v) => {
                core::set(&conn, KEY_VOLUME, &v.to_string())?;
            }
            Cmd::GetLang(tx) => {
                let value = core::get(&conn, KEY_LANG)?;
                // Клиент мог отменить запрос — воркер продолжает работать.
                let _ = tx.send(value);
            }
            Cmd::SetLang(lang) => {
                core::set(&conn, KEY_LANG, &lang)?;
            }
            Cmd::GetResume(tx) => {
                let value = match core::get(&conn, KEY_RESUME_PATH)? {
                    Some(path) => core::get(&conn, KEY_RESUME_POS)?
                        .and_then(|s| s.parse::<u64>().ok())
                        .map(|pos| (path, pos)),
                    None => None,
                };
                // Клиент мог отменить запрос — воркер продолжает работать.
                let _ = tx.send(value);
            }
            Cmd::SetResume(path, pos) => {
                core::set(&conn, KEY_RESUME_PATH, &path)?;
                core::set(&conn, KEY_RESUME_POS, &pos.to_string())?;
            }
            Cmd::ClearResume => {
                core::set(&conn, KEY_RESUME_PATH, "")?;
                core::set(&conn, KEY_RESUME_POS, "")?;
            }
            Cmd::IndexDir { path, response } => {
                let result = library::index_dir(&conn, &path);
                // Отменённый запрос не должен убивать всё хранилище.
                let _ = response.send(result);
            }
            Cmd::ListTracks(response) => {
                let result = core::list_tracks(&conn).map_err(anyhow::Error::from);
                // Отменённый запрос не должен убивать всё хранилище.
                let _ = response.send(result);
            }
        }
    }
    Ok(())
}

// Стандартное место файла БД: `$XDG_DATA_HOME/rap/rap.db`.
pub fn default_db_path() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".local/share"))
                .unwrap_or_else(std::env::temp_dir)
        });
    base.join("rap").join("rap.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("rap_store_{name}_{}", std::process::id()))
    }

    #[tokio::test]
    async fn volume_roundtrip() {
        let path = test_path("vol");
        let mut store = Store::open_at(&path);
        assert_eq!(store.get_volume().await, None);
        store.set_volume(0.7).await;
        assert_eq!(store.get_volume().await, Some(0.7));
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn volume_clamped() {
        let path = test_path("clamp");
        let mut store = Store::open_at(&path);
        store.set_volume(5.0).await;
        assert_eq!(store.get_volume().await, Some(1.0));
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn lang_roundtrip() {
        let path = test_path("lang");
        let mut store = Store::open_at(&path);
        assert_eq!(store.get_lang().await, None);
        store.set_lang("en").await;
        assert_eq!(store.get_lang().await, Some("en".to_string()));
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn store_survives_reopen() {
        let path = test_path("reopen");
        {
            let mut store = Store::open_at(&path);
            store.set_volume(0.4).await;
            store.set_lang("ru").await;
            store.shutdown();
        }
        let mut store = Store::open_at(&path);
        assert_eq!(store.get_volume().await, Some(0.4));
        assert_eq!(store.get_lang().await, Some("ru".to_string()));
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn resume_roundtrip() {
        let path = test_path("resume");
        let mut store = Store::open_at(&path);
        assert_eq!(store.get_resume().await, None);
        store.set_resume("/music/song.mp3", 42).await;
        assert_eq!(
            store.get_resume().await,
            Some(("/music/song.mp3".to_string(), 42))
        );
        store.clear_resume().await;
        assert_eq!(store.get_resume().await, None);
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn resume_survives_reopen() {
        let path = test_path("resume_reopen");
        {
            let mut store = Store::open_at(&path);
            store.set_resume("/music/song.flac", 7).await;
            store.shutdown();
        }
        let mut store = Store::open_at(&path);
        assert_eq!(
            store.get_resume().await,
            Some(("/music/song.flac".to_string(), 7))
        );
        store.shutdown();
        std::fs::remove_file(&path).expect("тестовый файл не удалился");
    }

    #[tokio::test]
    async fn index_and_list_tracks_via_store() {
        let path = test_path("index");
        let music = test_path("index_music");
        std::fs::create_dir_all(&music).expect("тестовая папка не создалась");
        std::fs::write(music.join("track.mp3"), b"not audio").unwrap();

        let mut store = Store::open_at(&path);
        assert_eq!(store.index_dir(&music).await.unwrap(), 1);
        let tracks = store.list_tracks().await.unwrap();
        assert_eq!(tracks.len(), 1);
        assert!(tracks[0].path.ends_with("track.mp3"));

        // Несуществующая папка — ошибка, а не пустой результат.
        assert!(store.index_dir(&music.join("нет")).await.is_err());
        store.shutdown();
        std::fs::remove_dir_all(&music).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn closed_store_is_safe() {
        let path = test_path("closed");
        let mut store = Store::open_at(&path);
        store.shutdown();
        assert_eq!(store.get_volume().await, None);
        assert_eq!(store.get_lang().await, None);
        assert_eq!(store.get_resume().await, None);
        assert!(store.index_dir(Path::new("/tmp")).await.is_err());
        assert!(store.list_tracks().await.is_err());
        store.set_volume(0.5).await;
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn invalid_resume_position_is_none() {
        let path = test_path("bad_resume");
        let mut store = Store::open_at(&path);
        {
            let conn = core::open(&path).expect("второе соединение с БД");
            core::set(&conn, KEY_RESUME_PATH, "/music/song.mp3").unwrap();
            core::set(&conn, KEY_RESUME_POS, "не число").unwrap();
        }
        assert_eq!(store.get_resume().await, None);
        store.shutdown();
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn invalid_db_path_gives_safe_empty_store() {
        // Каталог вместо файла БД: open_at должен отдать «пустое» хранилище,
        // а не паникует и не оставлять рабочий воркер.
        let path = test_path("bad_db");
        std::fs::create_dir_all(&path).unwrap();
        let mut store = Store::open_at(&path);
        assert!(store.error().is_some());
        assert_eq!(store.get_volume().await, None);
        assert_eq!(store.get_lang().await, None);
        assert_eq!(store.get_resume().await, None);
        assert!(store.list_tracks().await.is_err());
        store.shutdown();
        std::fs::remove_dir_all(&path).unwrap();
    }

    #[tokio::test]
    async fn dropped_getter_does_not_kill_worker() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let path = test_path("dropped_getter");
        let mut store = Store::open_at(&path);
        // Опрашиваем future ровно один раз: команда гарантированно уходит
        // в воркер, после чего future отменяется и ответ никому не нужен.
        {
            let getter = store.get_volume();
            let mut getter = std::pin::pin!(getter);
            let mut cx = Context::from_waker(Waker::noop());
            assert!(getter.as_mut().poll(&mut cx).is_pending());
        } // future сброшена вместе с заимствованием store

        store.set_volume(0.4).await;
        assert_eq!(store.get_volume().await, Some(0.4));
        assert!(store.error().is_none());
        store.shutdown();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn panicked_worker_is_reported_after_shutdown() {
        let mut store = Store {
            tx: None,
            worker: Some(std::thread::spawn(|| panic!("тестовая паника воркера"))),
            error: WorkerError::default(),
        };
        store.shutdown();
        let message = store.error().expect("паника воркера должна быть видна");
        assert!(message.contains("паникой"), "{message}");
    }

    #[tokio::test]
    async fn create_dir_failure_is_saved() {
        // Файл вместо папки: create_dir_all падает, причина должна быть видна.
        let path = test_path("bad_parent");
        std::fs::write(&path, b"not a dir").unwrap();
        let store = Store::open_at(&path.join("rap.db"));
        let error = store
            .error()
            .expect("ошибка создания папки должна быть видна");
        assert!(error.contains("не удалось создать папку"), "{error}");
        assert_eq!(store.get_volume().await, None);
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn sqlite_error_is_saved_not_panicked() {
        let path = test_path("db_error");
        let mut store = Store::open_at(&path);
        {
            // Триггер заставляет INSERT в settings падать — воркер должен
            // корректно остановиться и запомнить причину.
            let conn = core::open(&path).expect("второе соединение с БД");
            conn.execute_batch(
                "CREATE TRIGGER fail_settings BEFORE INSERT ON settings
                 BEGIN SELECT RAISE(ABORT, 'boom в БД'); END;",
            )
            .unwrap();
        }
        store.set_volume(0.5).await;
        assert_eq!(store.get_volume().await, None);
        let error = store.error().expect("ошибка воркера должна быть видна");
        assert!(error.contains("boom в БД"), "{error}");
        assert!(store.list_tracks().await.is_err());
        store.shutdown();
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn default_db_path_has_expected_layout() {
        let path = default_db_path();
        assert_eq!(path.file_name().unwrap(), "rap.db");
        assert_eq!(path.parent().unwrap().file_name().unwrap(), "rap");
    }
}
