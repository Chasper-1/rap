//! Локализация: строки интерфейса из TOML-файлов.
//!
//! Встроенные переводы (`lang/ru.toml`, `lang/en.toml`) компилируются в
//! крейт (`include_str!`). Поверх них применяется пользовательский файл
//! `lang_<код>.toml`, если он найден в `$XDG_CONFIG_HOME/rap/lang/`,
//! рядом с исполняемым файлом или в текущей папке: ключи из файла
//! заменяют встроенные, отсутствующие — остаются дефолтными.

use std::path::{Path, PathBuf};

// Встроенные переводы: код языка → содержимое TOML.
const EMBEDDED: [(&str, &str); 2] = [
    ("ru", include_str!("../lang/ru.toml")),
    ("en", include_str!("../lang/en.toml")),
];

// Все тексты интерфейса.
#[derive(Debug, Clone, PartialEq)]
pub struct Strings {
    // --- Ошибки запуска ---
    pub error_bad_path: String,
    pub error_is_file: String,
    pub error_raw_mode: String,
    pub error_alt_screen_enter: String,
    pub error_alt_screen_leave: String,
    pub render_error: String,
    pub error_config: String,
    pub error_line: String,
    pub error_usage: String,
    pub error_track_not_found: String,
    pub error_load_track: String,
    pub error_track_playback: String,
    pub error_file_not_found: String,
    pub error_file_permission: String,
    pub error_file_is_dir: String,
    pub error_file_io: String,

    // --- Интерфейс ---
    pub header: String,
    pub empty_dir: String,
    pub now_playing: String,
    pub paused: String,
    pub volume: String,
}

impl Default for Strings {
    fn default() -> Self {
        Self {
            error_bad_path: "Папка не найдена: {path}".into(),
            error_is_file: "Указанный путь — это файл, нужна папка".into(),
            error_raw_mode: "Не удалось переключить терминал в raw mode: {err}".into(),
            error_alt_screen_enter: "Не удалось включить альтернативный экран: {err}".into(),
            error_alt_screen_leave: "Не удалось выключить альтернативный экран: {err}".into(),
            render_error: "Ошибка отрисовки: {err}".into(),
            error_config: "Ошибка конфига: {err}".into(),
            error_line: "Ошибка: {err}".into(),
            error_usage: "Использование: rap <путь/к/аудиофайлу>".into(),
            error_track_not_found: "Файл не найден: {path}".into(),
            error_load_track: "Не удалось загрузить трек: {err}".into(),
            error_track_playback: "Ошибки воспроизведения {path}: {err}".into(),
            error_file_not_found: "{path}: файл не найден, проверьте путь".into(),
            error_file_permission: "{path}: отказано в доступе".into(),
            error_file_is_dir: "{path}: это каталог, а не аудиофайл".into(),
            error_file_io: "{path}: ошибка ввода-вывода".into(),
            header: "Папка: {path}".into(),
            empty_dir: "Пусто".into(),
            now_playing: "Сейчас играет: ".into(),
            paused: " (пауза)".into(),
            volume: "Громкость: {vol}%".into(),
        }
    }
}

impl Strings {
    // Загружает перевод для кода языка.
    // База — встроенный перевод для кода (если есть), затем поверх
    // применяется пользовательский файл, если он найден.
    pub fn load(lang: &str) -> Self {
        Self::load_with_error(lang).0
    }

    // То же, но с причиной, по которой пользовательский файл не применился.
    // Нечитаемый/битый файл не роняет приложение, но диагностика не теряется.
    pub fn load_with_error(lang: &str) -> (Self, Option<String>) {
        let mut s = Self::embedded(lang).unwrap_or_default();
        let error = match find_lang_file(lang) {
            Some(path) => s.merge_file(&path),
            None => None,
        };
        (s, error)
    }

    // Встроенный перевод для кода языка (парсится в момент загрузки).
    fn embedded(lang: &str) -> Option<Self> {
        let content = EMBEDDED
            .iter()
            .find(|(code, _)| code.eq_ignore_ascii_case(lang))
            .map(|(_, content)| *content)?;
        let mut s = Self::default();
        s.merge(content);
        Some(s)
    }

    // Применяет ключи из файла поверх текущих значений.
    // Причина, по которой файл не применился, возвращается наружу.
    fn merge_file(&mut self, path: &Path) -> Option<String> {
        let content = match std::fs::read_to_string(path) {
            Ok(c) => c,
            Err(e) => {
                return Some(format!(
                    "не удалось прочитать файл перевода {}: {e}",
                    path.display()
                ));
            }
        };
        let table = match content.parse::<toml::Table>() {
            Ok(t) => t,
            Err(e) => {
                return Some(format!("ошибка в файле перевода {}: {e}", path.display()));
            }
        };
        for (key, value) in table {
            if let Some(value) = value.as_str() {
                self.apply(&key, value);
            }
        }
        None
    }

    // Разбирает TOML и применяет найденные ключи.
    fn merge(&mut self, content: &str) {
        let Ok(table) = content.parse::<toml::Table>() else {
            return;
        };
        for (key, value) in table {
            let Some(value) = value.as_str() else {
                continue;
            };
            self.apply(&key, value);
        }
    }

    fn apply(&mut self, key: &str, value: &str) {
        match key {
            "error_bad_path" => self.error_bad_path = value.into(),
            "error_is_file" => self.error_is_file = value.into(),
            "error_raw_mode" => self.error_raw_mode = value.into(),
            "error_alt_screen_enter" => self.error_alt_screen_enter = value.into(),
            "error_alt_screen_leave" => self.error_alt_screen_leave = value.into(),
            "render_error" => self.render_error = value.into(),
            "error_config" => self.error_config = value.into(),
            "error_line" => self.error_line = value.into(),
            "error_usage" => self.error_usage = value.into(),
            "error_track_not_found" => self.error_track_not_found = value.into(),
            "error_load_track" => self.error_load_track = value.into(),
            "error_track_playback" => self.error_track_playback = value.into(),
            "error_file_not_found" => self.error_file_not_found = value.into(),
            "error_file_permission" => self.error_file_permission = value.into(),
            "error_file_is_dir" => self.error_file_is_dir = value.into(),
            "error_file_io" => self.error_file_io = value.into(),
            "header" => self.header = value.into(),
            "empty_dir" => self.empty_dir = value.into(),
            "now_playing" => self.now_playing = value.into(),
            "paused" => self.paused = value.into(),
            "volume" => self.volume = value.into(),
            _ => {}
        }
    }

    pub fn error_bad_path_with(&self, path: &str) -> String {
        self.error_bad_path.replace("{path}", path)
    }

    pub fn error_raw_mode_with(&self, err: &str) -> String {
        self.error_raw_mode.replace("{err}", err)
    }

    pub fn error_alt_screen_enter_with(&self, err: &str) -> String {
        self.error_alt_screen_enter.replace("{err}", err)
    }

    pub fn error_alt_screen_leave_with(&self, err: &str) -> String {
        self.error_alt_screen_leave.replace("{err}", err)
    }

    pub fn error_config_with(&self, err: &str) -> String {
        self.error_config.replace("{err}", err)
    }

    pub fn render_error_with(&self, err: &str) -> String {
        self.render_error.replace("{err}", err)
    }

    pub fn error_line_with(&self, err: &str) -> String {
        self.error_line.replace("{err}", err)
    }

    pub fn error_track_not_found_with(&self, path: &str) -> String {
        self.error_track_not_found.replace("{path}", path)
    }

    pub fn error_load_track_with(&self, err: &str) -> String {
        self.error_load_track.replace("{err}", err)
    }

    pub fn error_track_playback_with(&self, path: &str, err: &str) -> String {
        self.error_track_playback
            .replace("{path}", path)
            .replace("{err}", err)
    }

    pub fn error_file_not_found_with(&self, path: &str) -> String {
        self.error_file_not_found.replace("{path}", path)
    }

    pub fn error_file_permission_with(&self, path: &str) -> String {
        self.error_file_permission.replace("{path}", path)
    }

    pub fn error_file_is_dir_with(&self, path: &str) -> String {
        self.error_file_is_dir.replace("{path}", path)
    }

    pub fn error_file_io_with(&self, path: &str) -> String {
        self.error_file_io.replace("{path}", path)
    }

    pub fn header_with(&self, path: &str) -> String {
        self.header.replace("{path}", path)
    }

    pub fn volume_with(&self, volume_pct: u32) -> String {
        self.volume.replace("{vol}", &volume_pct.to_string())
    }
}

// Ищет `lang_<код>.toml`: в `$XDG_CONFIG_HOME/rap/lang/`, затем рядом с
// исполняемым файлом, затем в текущей папке.
fn find_lang_file(lang: &str) -> Option<PathBuf> {
    let file = format!("lang_{lang}.toml");

    if let Some(config) = std::env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(config).join("rap").join("lang").join(&file);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let p = exe.parent()?.join(&file);
        if p.exists() {
            return Some(p);
        }
    }
    let p = std::env::current_dir().ok()?.join(&file);
    if p.exists() { Some(p) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Уникальная тестовая папка: чтобы тесты не путались друг с другом
    // и не залипали на мусоре от прошлых запусков.
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("rap_i18n_tests").join(format!(
            "{}_{}",
            name,
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("тестовая папка не создалась");
        dir
    }

    // --- Встроенные переводы ---

    // Дефолты обязаны совпадать со встроенным ru.toml: если правили
    // ru.toml, но забыли Default — тест поймает рассинхрон.
    #[test]
    fn defaults_match_embedded_ru() {
        assert_eq!(Strings::load("ru"), Strings::default());
    }

    #[test]
    fn embedded_ru_all_fields_filled_and_placeholders_intact() {
        let s = Strings::load("ru");
        assert!(s.header.contains("{path}"));
        assert!(s.error_bad_path.contains("{path}"));
        assert!(s.error_raw_mode.contains("{err}"));
        assert!(s.error_alt_screen_enter.contains("{err}"));
        assert!(s.error_alt_screen_leave.contains("{err}"));
        assert!(s.error_config.contains("{err}"));
        assert!(s.error_line.contains("{err}"));
        assert!(s.volume.contains("{vol}"));
        assert!(!s.empty_dir.is_empty());
        assert!(!s.now_playing.is_empty());
        // paused тут не пустой, но это свойство конкретного перевода → без assert
    }

    #[test]
    fn embedded_en_is_full_translation() {
        let s = Strings::load("en");
        // Английский — реальный другой перевод, а не копия дефолтов
        assert_ne!(s, Strings::default());
        assert!(s.header.contains("Folder"));
        assert!(s.empty_dir.contains("Empty"));
        assert!(s.volume.contains("{vol}"));
    }

    #[test]
    fn lang_code_case_insensitive() {
        assert_eq!(Strings::load("RU"), Strings::load("ru"));
        assert_eq!(Strings::load("EN"), Strings::load("en"));
    }

    #[test]
    fn unknown_lang_falls_back_to_defaults() {
        assert_eq!(Strings::load("zz"), Strings::default());
        assert_eq!(Strings::load(""), Strings::default());
    }

    // --- Пользовательский файл поверх встроенного ---

    // Частичный override на иностранной базе: заменяет только указанные
    // ключи, а остальное берётся ИЗ ВСТРОЕННОГО перевода (не из дефолтов).
    #[test]
    fn partial_override_keeps_base_language() {
        let dir = test_dir("partial");
        let file = dir.join("lang_test.toml");
        std::fs::write(
            &file,
            "now_playing = \"Playing:\"\nunknown_key = \"ignored\"\n",
        )
        .unwrap();

        let mut s = Strings::load("en");
        assert_eq!(s.merge_file(&file), None);
        assert_eq!(s.now_playing, "Playing:");
        // не тронутые ключи — из встроенного английского
        assert!(s.header.contains("Folder"));
        assert!(s.empty_dir.contains("Empty"));
        std::fs::remove_dir_all(&dir).expect("тестовая папка не удалилась");
    }

    #[test]
    fn override_replaces_placeholder_text() {
        let dir = test_dir("placeholder");
        let file = dir.join("lang_test.toml");
        std::fs::write(
            &file,
            "header = \"Dir: {path}\"\nvolume = \"Loudness {vol}\"\n",
        )
        .unwrap();

        let mut s = Strings::default();
        assert_eq!(s.merge_file(&file), None);
        assert_eq!(s.header, "Dir: {path}");
        assert_eq!(s.header_with("/m"), "Dir: /m");
        assert_eq!(s.volume_with(7), "Loudness 7");
        std::fs::remove_dir_all(&dir).expect("тестовая папка не удалилась");
    }

    // Не-строковые значения (числа, булевы, таблицы) молча игнорируются:
    // в полях остаются дефолты.
    #[test]
    fn non_string_values_ignored() {
        let mut s = Strings::default();
        s.merge("header = 5\nvolume = true\nempty_dir = [1, 2]\n");
        assert_eq!(s.header, Strings::default().header);
        assert_eq!(s.volume, Strings::default().volume);
        assert_eq!(s.empty_dir, Strings::default().empty_dir);
    }

    #[test]
    fn bad_toml_ignored() {
        let mut s = Strings::default();
        s.merge("this is not toml <<<)");
        assert_eq!(s, Strings::default());
    }

    #[test]
    fn empty_file_no_change() {
        let mut s = Strings::default();
        s.merge("");
        s.merge("\n\n   \n");
        assert_eq!(s, Strings::default());
    }

    // Битый юникод: fs::read_to_string отвалится, merge не должен меняться.
    #[test]
    fn invalid_utf8_file_ignored() {
        let dir = test_dir("utf8");
        let file = dir.join("lang_bad.toml");
        std::fs::write(&file, [0xFF, 0xFE, 0x00]).unwrap();

        let mut s = Strings::default();
        let error = s.merge_file(&file).expect("причина должна быть видна");
        assert!(error.contains("не удалось прочитать"), "{error}");
        assert_eq!(s, Strings::default());
        std::fs::remove_dir_all(&dir).expect("тестовая папка не удалилась");
    }

    #[test]
    fn bad_toml_file_reports_reason() {
        let dir = test_dir("bad_toml");
        let file = dir.join("lang_bad.toml");
        std::fs::write(&file, "this is not toml <<<").unwrap();

        let mut s = Strings::default();
        let error = s
            .merge_file(&file)
            .expect("битый TOML должен сообщить причину");
        assert!(error.contains("ошибка в файле перевода"), "{error}");
        assert_eq!(s, Strings::default());
        std::fs::remove_dir_all(&dir).expect("тестовая папка не удалилась");
    }

    // Отсутствующего файла не существует — ничего не меняется.
    #[test]
    fn missing_file_no_change() {
        let mut s = Strings::default();
        let ghost = test_dir("missing").join("no_such_file.toml");
        assert!(s.merge_file(&ghost).is_some());
        assert_eq!(s, Strings::default());
    }

    // --- Форматтеры ---

    #[test]
    fn format_helpers() {
        let s = Strings::default();
        assert_eq!(s.volume_with(42), s.volume.replace("{vol}", "42"));
        assert!(s.error_bad_path_with("/x").contains("/x"));
        assert!(s.error_raw_mode_with("boom").contains("boom"));
        assert!(!s.error_raw_mode_with("boom").contains("{err}"));
        assert!(s.error_alt_screen_enter_with("boom").contains("boom"));
        assert!(s.error_alt_screen_leave_with("boom").contains("boom"));
        assert!(s.error_config_with("boom").contains("boom"));
        assert!(s.render_error_with("boom").contains("boom"));
        assert!(!s.render_error_with("boom").contains("{err}"));
        assert!(s.error_line_with("boom").contains("boom"));
        assert_eq!(
            s.header_with("/tmp/music"),
            s.header.replace("{path}", "/tmp/music")
        );
    }

    #[test]
    fn format_helpers_zero_volume() {
        let s = Strings::default();
        assert_eq!(s.volume_with(0), s.volume.replace("{vol}", "0"));
        assert_eq!(s.volume_with(100), s.volume.replace("{vol}", "100"));
    }
}
