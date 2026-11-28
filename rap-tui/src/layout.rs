//! Раскладки клавиатуры: перевод символа в физическую клавишу QWERTY.
//!
//! Kitty-протокол с `REPORT_ALTERNATE_KEYS` сообщает символ текущей
//! раскладки, а не физическую позицию клавиши. Привязки же заданы для
//! QWERTY: «к» (рус.) превращается в `r`, «ä» (нем.) — в `a` и т.д.

use crossterm::event::{Event, KeyCode, KeyEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Qwerty,
    Russian,
    Ukrainian,
    German,
    French,
}

// Пары «символы раскладки» → «символы на тех же физических клавишах QWERTY».
const RUSSIAN: &[(&str, &str)] = &[
    ("йцукенгшщзхъ", "qwertyuiop[]"),
    ("фывапролджэ", "asdfghjkl;'"),
    ("ячсмитьбю.", "zxcvbnm,./"),
    ("ё", "`"),
];

const UKRAINIAN: &[(&str, &str)] = &[
    ("йцукенгшщзхї", "qwertyuiop[]"),
    ("фівапролджє", "asdfghjkl;'"),
    ("ячсмитьбю.", "zxcvbnm,./"),
    ("ёґ", "``"),
];

const GERMAN: &[(&str, &str)] = &[
    ("qwertzuiopü+", "qwertyuiop[]"),
    ("asdfghjklöä", "asdfghjkl;'"),
    ("yxcvbnm,.ß", "zxcvbnm,./"),
    ("-", "/"),
];

const FRENCH: &[(&str, &str)] = &[
    ("azertyuiop^$", "qwertyuiop[]"),
    ("qsdfghjklmù", "asdfghjkl;'"),
    ("wxcvbn,;:!", "zxcvbnm,./"),
];

fn map_char(table: &[(&str, &str)], c: char) -> Option<char> {
    table.iter().find_map(|(from, to)| {
        from.chars()
            .zip(to.chars())
            .find(|(source, _)| *source == c)
            .map(|(_, target)| target)
    })
}

// Раскладка из переменных окружения (LANG / LC_ALL): «ru_RU.UTF-8» → Russian.
pub fn layout_from_locale(locale: &str) -> Layout {
    let code = locale
        .split(['.', '_', '-'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    match code.as_str() {
        "ru" | "be" => Layout::Russian,
        "uk" | "ua" => Layout::Ukrainian,
        "de" => Layout::German,
        "fr" => Layout::French,
        _ => Layout::Qwerty,
    }
}

impl Layout {
    // Определяет раскладку по LANG / LC_ALL. Неизвестная — QWERTY.
    pub fn detect() -> Self {
        let locale = std::env::var("LANG")
            .or_else(|_| std::env::var("LC_ALL"))
            .unwrap_or_default();
        layout_from_locale(&locale)
    }

    // Физическая QWERTY-клавиша для символа текущей раскладки.
    pub fn physical_char(self, c: char) -> Option<char> {
        let lower = c.to_lowercase().next()?;
        let mapped = match self {
            Self::Qwerty => lower,
            Self::Russian => map_char(RUSSIAN, lower)?,
            Self::Ukrainian => map_char(UKRAINIAN, lower)?,
            Self::German => map_char(GERMAN, lower)?,
            Self::French => map_char(FRENCH, lower)?,
        };
        Some(if c.is_uppercase() {
            mapped.to_ascii_uppercase()
        } else {
            mapped
        })
    }

    // Нормализует код клавиши, оставляя служебные клавиши как есть.
    pub fn normalize_code(self, code: KeyCode) -> KeyCode {
        match code {
            KeyCode::Char(c) => KeyCode::Char(self.physical_char(c).unwrap_or(c)),
            other => other,
        }
    }

    pub fn normalize_event(self, event: Event) -> Event {
        match event {
            Event::Key(key) => Event::Key(KeyEvent {
                code: self.normalize_code(key.code),
                ..key
            }),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    #[test]
    fn russian_letters_map_to_qwerty_positions() {
        assert_eq!(Layout::Russian.physical_char('к'), Some('r'));
        assert_eq!(Layout::Russian.physical_char('л'), Some('k'));
        assert_eq!(Layout::Russian.physical_char('й'), Some('q'));
        assert_eq!(Layout::Russian.physical_char('ф'), Some('a'));
        assert_eq!(Layout::Russian.physical_char('я'), Some('z'));
        assert_eq!(Layout::Russian.physical_char('К'), Some('R'));
        assert_eq!(Layout::Russian.physical_char('щ'), Some('o'));
    }

    #[test]
    fn other_layouts() {
        assert_eq!(Layout::Ukrainian.physical_char('і'), Some('s'));
        assert_eq!(Layout::Ukrainian.physical_char('ї'), Some(']'));
        assert_eq!(Layout::German.physical_char('z'), Some('y'));
        assert_eq!(Layout::German.physical_char('ü'), Some('['));
        assert_eq!(Layout::German.physical_char('ö'), Some(';'));
        assert_eq!(Layout::French.physical_char('a'), Some('q'));
        assert_eq!(Layout::French.physical_char('z'), Some('w'));
        assert_eq!(Layout::French.physical_char('m'), Some(';'));
    }

    #[test]
    fn qwerty_keeps_characters() {
        assert_eq!(Layout::Qwerty.physical_char('q'), Some('q'));
        assert_eq!(Layout::Qwerty.physical_char(' '), Some(' '));
    }

    #[test]
    fn locale_detection() {
        assert_eq!(layout_from_locale("ru_RU.UTF-8"), Layout::Russian);
        assert_eq!(layout_from_locale("uk_UA.UTF-8"), Layout::Ukrainian);
        assert_eq!(layout_from_locale("de_DE"), Layout::German);
        assert_eq!(layout_from_locale("fr_FR.UTF-8"), Layout::French);
        assert_eq!(layout_from_locale("en_US.UTF-8"), Layout::Qwerty);
        assert_eq!(layout_from_locale(""), Layout::Qwerty);
    }

    #[test]
    fn normalize_preserves_modifiers_and_special_keys() {
        let key = KeyEvent {
            code: KeyCode::Char('к'),
            modifiers: KeyModifiers::CONTROL,
            ..KeyEvent::new(KeyCode::Char('к'), KeyModifiers::NONE)
        };
        let Event::Key(normalized) = Layout::Russian.normalize_event(Event::Key(key)) else {
            panic!("ключевое событие осталось ключевым");
        };
        assert_eq!(normalized.code, KeyCode::Char('r'));
        assert_eq!(normalized.modifiers, KeyModifiers::CONTROL);

        assert_eq!(Layout::Russian.normalize_code(KeyCode::Up), KeyCode::Up);
    }

    // Каждая раскладка — взаимно-однозначное соответствие физическим
    // клавишам: ошибка в таблице ломает привязки сразу для всех символов.
    #[test]
    fn layout_tables_are_consistent() {
        for table in [RUSSIAN, UKRAINIAN, GERMAN, FRENCH] {
            for (from, to) in table {
                assert_eq!(from.chars().count(), to.chars().count());
                for source in from.chars() {
                    let mut seen = 0;
                    for (other, _) in table {
                        seen += usize::from(other.contains(source));
                    }
                    assert_eq!(seen, 1, "символ {source} дублируется в таблице");
                }
            }
        }
    }

    #[test]
    fn unmapped_char_is_left_as_is() {
        assert_eq!(Layout::Russian.physical_char('€'), None);
        assert_eq!(
            Layout::Russian.normalize_code(KeyCode::Char('€')),
            KeyCode::Char('€')
        );
        assert_eq!(Layout::German.physical_char(' '), None);
    }

    #[test]
    fn normalize_leaves_mouse_events_untouched() {
        use crossterm::event::MouseEvent;

        let event = Event::Mouse(MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 3,
            row: 7,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(Layout::Russian.normalize_event(event.clone()), event);
    }
}
