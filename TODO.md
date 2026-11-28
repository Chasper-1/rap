# TODO

## 1. rap-engine: метаданные и ошибки

- [x] `AudioEngine::new()` → `anyhow::Result<Self>` (нет устройства → ошибка, а не `expect`).
- [x] `probe.rs`: добавить `probe_metadata(path) -> Option<TrackMeta>` — длительность, кодек, sample_rate, каналы, битрейт, теги (artist/album/title) через symphonia. + юнит-тесты.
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
- [x] `app.rs`: `on_key` перевести на `KeyBindings` из конфига; `or_die` оставить только для мёртвого интерфейса (канал закрыт); seek/play/volume — нефатальные, ошибка уходит в статус движка.
- [x] `ui.rs`: выделенная строка ошибки (одна, над полоской прогресса), очищается при успешной команде.

## 4. Проверка

- [x] `cargo check --workspace` — 0 ошибок.
- [x] `cargo clippy --workspace --all-targets` — 0 варнингов.
- [x] `cargo test --workspace` — все тесты зелёные.
