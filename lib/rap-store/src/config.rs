//! Конфиг плеера: файл `$XDG_CONFIG_HOME/rap/config.toml` (по умолчанию
//! `~/.config/rap/config.toml`). Отсутствующий файл — дефолтные настройки,
//! битый файл — ошибка (молча дефолтами не подменяем).

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use serde::{Deserialize, Deserializer, Serialize};

// Клавиша в конфиге: либо имя (`Up`, `Space`, `Enter`), либо символ
// (`q`, `+`). Внутри хранится канонический вид, чтобы сравнение с
// клавишами из терминала было простым.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Key(String);

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(de)?;
        Self::parse(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("неизвестная клавиша: {raw}")))
    }
}

impl Key {
    pub fn named(name: &str) -> Self {
        Self(name.to_owned())
    }

    pub fn char(c: char) -> Self {
        if c == ' ' {
            Self::named("Space")
        } else {
            Self(format!("Char({c})"))
        }
    }

    // Разбирает строку из конфига. `None` — неизвестный формат.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Some(inner) = s.strip_prefix("Char(").and_then(|r| r.strip_suffix(')')) {
            let mut chars = inner.chars();
            return match (chars.next(), chars.next()) {
                (Some(c), None) => Some(Self::char(c)),
                _ => None,
            };
        }
        let named = match s.to_ascii_lowercase().as_str() {
            "up" => "Up",
            "down" => "Down",
            "home" => "Home",
            "end" => "End",
            "enter" | "return" => "Enter",
            "backspace" => "Backspace",
            "left" => "Left",
            "right" => "Right",
            "esc" | "escape" => "Esc",
            "tab" => "Tab",
            " " | "space" => "Space",
            _ => {
                let mut chars = s.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => return Some(Self::char(c)),
                    _ => return None,
                }
            }
        };
        Some(Self::named(named))
    }
}

// Действие плеера, привязанное к клавишам.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Home,
    End,
    Activate,
    Back,
    SeekBack,
    SeekForward,
    Quit,
    TogglePause,
    VolumeUp,
    VolumeDown,
}

// Все привязки клавиш. По умолчанию — те, что были зашиты в app.rs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeyBindings {
    pub up: Vec<Key>,
    pub down: Vec<Key>,
    pub home: Vec<Key>,
    pub end: Vec<Key>,
    pub activate: Vec<Key>,
    pub back: Vec<Key>,
    pub seek_back: Vec<Key>,
    pub seek_forward: Vec<Key>,
    pub quit: Vec<Key>,
    pub toggle_pause: Vec<Key>,
    pub volume_up: Vec<Key>,
    pub volume_down: Vec<Key>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        let keys = |s: &[&str]| s.iter().map(|k| Key::parse(k).unwrap()).collect();
        Self {
            up: keys(&["Up"]),
            down: keys(&["Down"]),
            home: keys(&["Home"]),
            end: keys(&["End"]),
            activate: keys(&["Enter"]),
            back: keys(&["Backspace"]),
            seek_back: keys(&["Left"]),
            seek_forward: keys(&["Right"]),
            quit: keys(&["q"]),
            toggle_pause: keys(&["Space"]),
            volume_up: keys(&["+", "="]),
            volume_down: keys(&["-", "_"]),
        }
    }
}

impl KeyBindings {
    // Возвращает действие для нажатой клавиши (первое совпадение).
    pub fn action(&self, key: &Key) -> Option<Action> {
        use Action::*;
        [
            (&self.up, Up),
            (&self.down, Down),
            (&self.home, Home),
            (&self.end, End),
            (&self.activate, Activate),
            (&self.back, Back),
            (&self.seek_back, SeekBack),
            (&self.seek_forward, SeekForward),
            (&self.quit, Quit),
            (&self.toggle_pause, TogglePause),
            (&self.volume_up, VolumeUp),
            (&self.volume_down, VolumeDown),
        ]
        .into_iter()
        .find_map(|(keys, action)| keys.contains(key).then_some(action))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub keys: KeyBindings,
}

// Стандартный путь конфига.
pub fn default_config_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".config"))
                .unwrap_or_else(std::env::temp_dir)
        });
    base.join("rap").join("config.toml")
}

// Загружает конфиг. Нет файла — дефолты; битый файл — ошибка.
pub fn load_config() -> anyhow::Result<Config> {
    load_config_at(&default_config_path())
}

pub fn load_config_at(path: &Path) -> anyhow::Result<Config> {
    // `exists()` прячет ошибки stat (нет прав, битый путь): только
    // отсутствие файла — повод для дефолтов, остальное — ошибка.
    if let Err(e) = std::fs::metadata(path) {
        if e.kind() == std::io::ErrorKind::NotFound {
            return Ok(Config::default());
        }
        return Err(anyhow!(e).context(format!("не удалось проверить конфиг {}", path.display())));
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("не удалось прочитать конфиг {}", path.display()))?;
    toml::from_str(&content).with_context(|| format!("ошибка в конфиге {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join("rap_config_tests")
            .join(format!("{name}_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    #[test]
    fn defaults_match_old_bindings() {
        let k = KeyBindings::default();
        assert_eq!(k.action(&Key::named("Up")), Some(Action::Up));
        assert_eq!(k.action(&Key::named("Down")), Some(Action::Down));
        assert_eq!(k.action(&Key::named("Home")), Some(Action::Home));
        assert_eq!(k.action(&Key::named("End")), Some(Action::End));
        assert_eq!(k.action(&Key::named("Enter")), Some(Action::Activate));
        assert_eq!(k.action(&Key::named("Backspace")), Some(Action::Back));
        assert_eq!(k.action(&Key::named("Left")), Some(Action::SeekBack));
        assert_eq!(k.action(&Key::named("Right")), Some(Action::SeekForward));
        assert_eq!(k.action(&Key::char('q')), Some(Action::Quit));
        assert_eq!(k.action(&Key::char(' ')), Some(Action::TogglePause));
        assert_eq!(k.action(&Key::char('+')), Some(Action::VolumeUp));
        assert_eq!(k.action(&Key::char('=')), Some(Action::VolumeUp));
        assert_eq!(k.action(&Key::char('-')), Some(Action::VolumeDown));
        assert_eq!(k.action(&Key::char('_')), Some(Action::VolumeDown));
        assert_eq!(k.action(&Key::char('z')), None);
    }

    #[test]
    fn key_parse_forms() {
        assert_eq!(Key::parse("q"), Some(Key::char('q')));
        assert_eq!(Key::parse("Char(ж)"), Some(Key::char('ж')));
        assert_eq!(Key::parse("Space"), Some(Key::char(' ')));
        assert_eq!(Key::parse("Enter"), Some(Key::named("Enter")));
        assert_eq!(Key::parse("Esc"), Some(Key::named("Esc")));
        assert_eq!(Key::parse("esc"), Some(Key::named("Esc")));
        assert_eq!(Key::parse("Escape"), Some(Key::named("Esc")));
        assert_eq!(Key::parse("  up  "), Some(Key::named("Up")));
        assert_eq!(Key::parse("Char(ab)"), None);
        assert_eq!(Key::parse("zzz"), None);
    }

    #[test]
    fn missing_file_is_default() {
        let path = config_dir("missing");
        if path.exists() {
            std::fs::remove_file(&path).expect("тестовый конфиг не удалился");
        }
        assert_eq!(load_config_at(&path).unwrap(), Config::default());
    }

    #[test]
    fn partial_config_keeps_defaults() {
        let path = config_dir("partial");
        std::fs::write(&path, "[keys]\nquit = [\"x\", \"Esc\"]\n").unwrap();
        let config = load_config_at(&path).unwrap();
        let esc = Key::parse("Esc").expect("Esc должен разбираться");
        assert_eq!(config.keys.action(&Key::char('x')), Some(Action::Quit));
        assert_eq!(config.keys.action(&esc), Some(Action::Quit));
        assert_eq!(config.keys.action(&Key::char('q')), None);
        assert_eq!(config.keys.action(&Key::named("Up")), Some(Action::Up));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn escape_aliases_work_in_config() {
        let path = config_dir("escape_alias");
        std::fs::write(&path, "[keys]\nquit = [\"Escape\", \"esc\"]\n").unwrap();
        let config = load_config_at(&path).unwrap();
        let esc = Key::parse("Esc").expect("Esc должен разбираться");
        assert_eq!(config.keys.action(&esc), Some(Action::Quit));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn named_aliases_and_char_forms() {
        assert_eq!(Key::parse("return"), Some(Key::named("Enter")));
        assert_eq!(Key::parse("space"), Some(Key::char(' ')));
        assert_eq!(Key::parse("Char( )"), Some(Key::char(' ')));
        assert_eq!(Key::parse("Char(ы)"), Some(Key::char('ы')));
        assert_eq!(Key::parse("Tab"), Some(Key::named("Tab")));
        assert_eq!(Key::parse("Char()"), None);
    }

    #[test]
    fn unknown_key_in_file_is_error() {
        let path = config_dir("unknown_key");
        std::fs::write(&path, "[keys]\nquit = [\"not-a-key\"]\n").unwrap();
        assert!(load_config_at(&path).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn broken_toml_is_error() {
        let path = config_dir("broken");
        std::fs::write(&path, "[keys\nquit = ???").unwrap();
        assert!(load_config_at(&path).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn directory_instead_of_file_is_error() {
        let path = config_dir("directory");
        std::fs::create_dir_all(&path).unwrap();
        assert!(load_config_at(&path).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn duplicate_binding_uses_first_action() {
        let path = config_dir("duplicate");
        std::fs::write(&path, "[keys]\nup = [\"x\"]\nquit = [\"x\"]\n").unwrap();
        let config = load_config_at(&path).unwrap();
        assert_eq!(config.keys.action(&Key::char('x')), Some(Action::Up));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
