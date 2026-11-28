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

fn main() {
    let (lang_arg, path_arg) = parse_args();
    let store = Store::open();
    let store_error = store.error_handle();

    // Язык: аргумент --lang имеет приоритет, иначе — сохранённый в БД.
    let lang = match lang_arg {
        Some(l) => l,
        None => store.get_lang().unwrap_or_else(|| "ru".to_string()),
    };
    store.set_lang(&lang);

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

    let root = match path_arg {
        Some(p) => {
            let path = PathBuf::from(&p);
            if !path.exists() {
                fail(&strings.error_bad_path_with(&p), &strings, &store_error);
            }
            path
        }
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(e) => fail(
                &strings.render_error_with(&format!("{e:#}")),
                &strings,
                &store_error,
            ),
        },
    };

    // Текущий каталог — явный выбор сеанса, показываем сразу его.
    let mut stack = vec![root];

    if let Err(e) = run(&strings, store, &mut stack, config) {
        eprintln!("{}", strings.render_error_with(&e.to_string()));
        if let Some(store_err) = store_error.get() {
            eprintln!("{}", strings.error_line_with(&store_err));
        }
        exit(1);
    }
}

fn run(
    strings: &Strings,
    store: Store,
    stack: &mut Vec<PathBuf>,
    config: config::Config,
) -> anyhow::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        crossterm::event::EnableMouseCapture,
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        )
    )?;

    let root = stack.pop().unwrap_or_else(|| PathBuf::from("."));
    let run_result = (|| -> anyhow::Result<()> {
        let mut app = app::App::init(strings.clone(), store, root, config)?;
        app.run()?;
        Ok(())
    })();

    // Всегда восстанавливаем терминал, даже если приложение упало.
    let restore_result = (|| -> anyhow::Result<()> {
        disable_raw_mode()?;
        execute!(
            io::stdout(),
            PopKeyboardEnhancementFlags,
            crossterm::event::DisableMouseCapture,
            LeaveAlternateScreen
        )?;
        Ok(())
    })();

    run_result.and(restore_result)
}

fn parse_args() -> (Option<String>, Option<String>) {
    let mut lang = None;
    let mut path = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--lang" | "-l" => lang = args.next(),
            "--path" | "-p" => path = args.next(),
            other => {
                if path.is_none() {
                    path = Some(other.to_string());
                }
            }
        }
    }
    (lang, path)
}
