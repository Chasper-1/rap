# TODO

## 1. rap-engine: метаданные и ошибки

- [x] `AudioEngine::new()` → `anyhow::Result<Self>` (нет устройства → ошибка, а не `expect`).
- [x] `probe.rs`: `probe_metadata(path) -> anyhow::Result<TrackMeta>` — длительность, кодек, sample_rate, каналы, битрейт, теги (artist/album/title) через symphonia; причина ошибки сохраняется. RIFF INFO читается потоково. + юнит-тесты.
- [x] `status.rs`: добавить в `EngineStatus` поле `error: Option<String>`.
- [x] `engine.rs`: нефатальные ошибки (файл не открылся, seek не удался) → писать в `status.error`, цикл не должен умирать. Убрать `eprintln!`.
- [x] `source_factory.rs`: `open_source` → `Result` вместо `Option`.

## 2. rap-store: конфиг, библиотека

- [x] `scanner.rs` и `queue.rs` перенесены из rap-tui в отдельный крейт `lib/rap-core` (не-UIшная логика плеера).
- [x] Локализация: отдельный крейт `lib/rap-i18n`, строки в TOML (`lang/ru.toml`, `lang/en.toml` встроены в бинарник; пользовательский `lang_<код>.toml` ищется в `$XDG_CONFIG_HOME/rap/lang/`, рядом с exe и в cwd).
- [x] `config.rs`: `Config` + `KeyBindings` (toml + serde), файл `~/.config/rap/config.toml`.
  - `load_config() -> anyhow::Result<Config>` — битый файл → ошибка, дефолтов нет.
  - Дефолтные клавиши = текущие из `rap-tui/src/app.rs` (Up/Down/Home/End/Enter/Backspace/Left/Right/q/пробел/+/-).
- [x] `core.rs`: таблица `tracks (path PRIMARY KEY, duration, codec, sample_rate, channels, bitrate, artist, album, title, mtime)`.
- [x] `library.rs`: рекурсивное сканирование папки + сбор метаданных (через rap-engine `probe_metadata`) + запись в БД.

## 3. rap-tui: только картинка + ввод

- [x] `layout.rs`: таблица `char → физическая клавиша QWERTY` (русская, украинская, немецкая, французская и т.д.).
- [x] `input.rs`: включить kitty-протокол (`PushKeyboardEnhancementFlags` — `DISAMBIGUATE_ESCAPE_CODES | REPORT_EVENT_TYPES | REPORT_ALL_KEYS_AS_ESCAPE_CODES | REPORT_ALTERNATE_KEYS`; в `main.rs`) + нормализация букв через `layout.rs`.
- [x] `app.rs`: `on_key` перевести на `KeyBindings` из конфига; `or_die` удалён — ошибки движка/отрисовки/ввода возвращаются наружу; seek/play/volume — нефатальные, ошибка уходит в статус движка.
- [x] `ui.rs`: выделенная строка ошибки (одна, над полоской прогресса), очищается при успешной команде.

## 4. Повторный аудит обработки ошибок

- [x] `scanner::scan_dir` — ошибки отдельных записей каталога возвращаются, а не пропускаются.
- [x] TUI: причины ошибок чтения терминала, паники потока ввода, `rescan`, `probe_duration` и БД после `shutdown()` показываются/возвращаются наружу.
- [x] `app.rs`: `combined_error` показывает все причины сразу, постоянная ошибка движка/БД не перекрывает свежую.
- [x] CLI: причина из `engine.error()` включается в сообщение, ошибки декодирования во время воспроизведения не теряются.
- [x] `Store`: отменённый `oneshot`-запрос не завершает воркер; паника воркера и отравленный мутекс больше не скрываются; комментарий о контракте исправлен.
- [x] `DecodeErrorSink`: отравленный мутекс не прячет причину ошибки декодирования.
- [x] TUI: отказ получить размер терминала при клике мышью — ошибка, а не тихий fallback.
- [x] `enable_raw_mode` — причина `io::Error` включается в локализованное сообщение.

## 5. Финал аудита: скрытые паники и потерянные причины

- [x] `probe.rs`: `sample_rate = 0` в битом контейнере больше не вызывает панику `Duration::from_secs_f64` (безопасный fallback → `None`).
- [x] `probe_duration_result()` возвращает причину ошибки чтения/probe; `probe_duration()` оставлен как упрощённый `Option`.
- [x] TUI: `probe_duration_blocking` передаёт ошибку probing в `notice`, а не только `JoinError`.
- [x] `App::run`: ранние `?`/возврат заменены накоплением ошибки — позиция сохраняется, `engine.shutdown()`/`store.shutdown()` выполняются, все слоты читаются.
- [x] `combined_error` собирает все причины (цикл, shutdown, движок, БД, ввод, `notice`) без дублей; `run()` возвращает `Err` при наличии причины.
- [x] `engine.rs`: вместо одного перезаписываемого слота — `Vec<String>` с dedupe; успешные pause/resume/volume не стирают старые ошибки, новый трек очищает слот.
- [x] CLI: `shutdown()` не перекрывает основную причину; пустые аргументы — ненулевой exit code.
- [x] `rap-tui/src/main.rs`: ранние выходы печатают ошибку Store через `WorkerError`; `App::init` больше не теряет слот; `Strings::load_with_error` печатает причину битого пользовательского перевода.
- [x] `rap-tui/src/ui.rs`: размер терминала передаётся явно; отказ `terminal::size()` — ошибка, а не тихий `(80, 24)`.
- [x] `config.rs`: `exists()` заменён на `fs::metadata` — ошибки stat, кроме `NotFound`, сообщаются.

## 6. Проверка

- [x] `cargo fmt --all` — форматирование применено.
- [x] `cargo check --workspace --all-targets` — 0 ошибок.
- [x] `cargo check --workspace --release` — 0 ошибок.
- [x] `cargo clippy --workspace --all-targets` — 0 варнингов.
- [x] `cargo test --workspace` — все тесты зелёные (144 теста).
