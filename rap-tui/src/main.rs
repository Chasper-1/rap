mod app;
mod input;
mod layout;
mod ui;

use std::io;
use std::path::PathBuf;
use std::process::exit;

use crossterm::event::{
    KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use rap_i18n::Strings;
use rap_store::config;
use rap_store::{Store, WorkerError};

// Ранний выход до запуска приложения: показываем и основную причину, и
// ошибку хранилища, если она накопилась до этого момента.
fn fail(message: &str, strings: &Strings, store_error: &WorkerError) -> ! {
    eprintln!("{message}");
    if let Some(e) = store_error.get() {
        eprintln!("{}", strings.error_line_with(&e));
    }
    exit(1)
}

#[tokio::main]
async fn main() {
    let (lang_arg, path_arg) = parse_args();
    let store = Store::open();
    let store_error = store.error_handle();

    // Язык: аргумент --lang имеет приоритет, иначе — сохранённый в БД.
    let lang = match lang_arg {
        Some(l) => l,
        None => store.get_lang().await.unwrap_or_else(|| "ru".to_string()),
    };
    store.set_lang(&lang).await;

    let (strings, strings_error) = Strings::load_with_error(&lang);
    if let Some(e) = strings_error {
        // Деградация не фатальна, но правки пользователя не пропали молча.
        eprintln!("{}", strings.error_line_with(&e));
    }

    // Битый конфиг — ошибка, а не тихий возврат к дефолтам.
    let config = match config::load_config() {
        Ok(config) => config,
        Err(e) => fail(
            &strings.error_config_with(&format!("{e:#}")),
            &strings,
            &store_error,
        ),
    };

    let root =
        path_arg.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    if !root.exists() {
        fail(
            &strings.error_bad_path_with(&root.display().to_string()),
            &strings,
            &store_error,
        );
    }
    if !root.is_dir() {
        fail(&strings.error_is_file, &strings, &store_error);
    }

    if let Err(e) = enable_raw_mode() {
        fail(
            &strings.error_raw_mode_with(&e.to_string()),
            &strings,
            &store_error,
        );
    }
    let mut stdout = io::stdout();
    // EnableMouseCapture перехватывает клики терминалом — текст не выделяется.
    // Kitty-флаги дают точные коды клавиш и разделяют Press/Repeat/Release.
    let kitty_flags = KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
        | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS;
    if let Err(e) = execute!(
        stdout,
        EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
        PushKeyboardEnhancementFlags(kitty_flags)
    ) {
        // Raw mode уже включён — обязательно вернуть терминал перед выходом.
        let _ = disable_raw_mode();
        fail(
            &strings.error_alt_screen_enter_with(&e.to_string()),
            &strings,
            &store_error,
        );
    }

    // Приложение владеет хранилищем дальше: одно соединение на процесс.
    let app_result = match app::App::init(strings.clone(), store, root, config).await {
        Ok(mut app) => app.run().await,
        Err(e) => Err(e),
    };

    // Восстанавливаем терминал при ЛЮБОМ исходе: ошибка приложения не
    // должна оставлять пользователя в альтернативном экране и raw mode.
    let mut failed = false;
    if let Err(e) = execute!(
        stdout,
        crossterm::event::DisableMouseCapture,
        PopKeyboardEnhancementFlags,
        LeaveAlternateScreen
    ) {
        eprintln!("{}", strings.error_alt_screen_leave_with(&e.to_string()));
        failed = true;
    }
    if let Err(e) = disable_raw_mode() {
        eprintln!(
            "{}",
            strings.error_line_with(&format!("не удалось выключить raw mode: {e}"))
        );
        failed = true;
    }
    if let Err(e) = app_result {
        eprintln!("{e:#}");
        failed = true;
    }
    // Store мог быть перемещён в App и упасть в init: слот переживает его.
    if let Some(e) = store_error.get() {
        eprintln!("{}", strings.error_line_with(&e));
        failed = true;
    }
    if failed {
        exit(1);
    }
}

// Разбор аргументов: `rap-tui [путь-к-папке] [--lang код]`.
// `--lang` вернётся как `Some`, если был указан.
fn parse_args() -> (Option<String>, Option<PathBuf>) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    parse_args_from(&args)
}

fn parse_args_from(args: &[String]) -> (Option<String>, Option<PathBuf>) {
    let mut lang = None;
    let mut path = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--lang" && i + 1 < args.len() {
            lang = Some(args[i + 1].clone());
            i += 2;
        } else {
            if args[i] == "--lang" {
                i += 1; // --lang без значения — игнорируем, не создаём файл "--lang"
                continue;
            }
            path = Some(PathBuf::from(&args[i]));
            i += 1;
        }
    }
    (lang, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_no_args() {
        let (lang, path) = parse_args_from(&[]);
        assert!(lang.is_none());
        assert!(path.is_none());
    }

    #[test]
    fn parse_lang_and_path() {
        let args = vec![
            "--lang".to_string(),
            "ru".to_string(),
            "/tmp/music".to_string(),
        ];
        let (lang, path) = parse_args_from(&args);
        assert_eq!(lang, Some("ru".to_string()));
        assert_eq!(path, Some(PathBuf::from("/tmp/music")));
    }

    #[test]
    fn parse_lang_without_value_is_ignored() {
        let args = vec!["--lang".to_string()];
        let (lang, path) = parse_args_from(&args);
        assert!(lang.is_none());
        assert!(path.is_none());
    }

    // Путь с пробелами приходит одним аргументом (квотится шеллом).
    #[test]
    fn parse_path_with_spaces() {
        let args = vec!["/tmp/my music/папка".to_string()];
        let (lang, path) = parse_args_from(&args);
        assert!(lang.is_none());
        assert_eq!(path, Some(PathBuf::from("/tmp/my music/папка")));
    }

    // Два позиционных аргумента: побеждает последний (как и раньше),
    // это фиксирует текущее поведение от случайных регрессий.
    #[test]
    fn parse_multiple_paths_last_wins() {
        let args = vec!["/a".to_string(), "/b".to_string()];
        let (_, path) = parse_args_from(&args);
        assert_eq!(path, Some(PathBuf::from("/b")));
    }

    // Порядок аргументов свободный: путь до/после --lang.
    #[test]
    fn parse_path_before_lang() {
        let args = vec!["/music".to_string(), "--lang".to_string(), "en".to_string()];
        let (lang, path) = parse_args_from(&args);
        assert_eq!(lang, Some("en".to_string()));
        assert_eq!(path, Some(PathBuf::from("/music")));
    }

    // Неизвестные флаги считаются путями (текущее поведение), а вот
    // значение --lang всегда уходит в язык, даже если похоже на флаг.
    #[test]
    fn parse_lang_takes_next_token_unconditionally() {
        let args = vec![
            "--lang".to_string(),
            "--weird".to_string(),
            "/music".to_string(),
        ];
        let (lang, path) = parse_args_from(&args);
        assert_eq!(lang, Some("--weird".to_string()));
        assert_eq!(path, Some(PathBuf::from("/music")));
    }

    #[test]
    fn escape_config_alias_matches_terminal_key() {
        use crossterm::event::KeyCode;
        use rap_store::config::Key;

        let from_config = Key::parse("Escape").expect("Escape должен разбираться");
        assert_eq!(crate::app::config_key(KeyCode::Esc), Some(from_config));
    }
}
