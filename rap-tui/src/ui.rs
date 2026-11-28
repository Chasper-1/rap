use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Attribute, Print};
use crossterm::terminal::{Clear, ClearType};

use rap_core::scanner::Entry;
use rap_i18n::Strings;

// Частичные блоки заполнения (1/8 .. 7/8 ширины символа): точный край
// полоски. Пустая часть — пробелы, поэтому тёмный «хвост» частичного
// блока сливается с фоном терминала и дыры не видно.
const PARTIAL_BLOCKS: [char; 7] = ['▏', '▎', '▍', '▌', '▋', '▊', '▉'];

// Полоска прогресса: границы '[ ]' схематично обозначают её место,
// заполнение — '█', край — частичный блок 1/8 (▏..▉), пустая часть —
// пробелы. Без цветов — видна в любой теме терминала. width — общая
// ширина, включая скобки. progress — 0..1.
pub fn progress_bar(progress: f32, width: usize) -> String {
    if width < 2 {
        return String::new();
    }
    let inner = width - 2;
    // Ширина заполнения в восьмушках символа
    let eighths = (progress.clamp(0.0, 1.0) * inner as f32 * 8.0).round() as usize;
    let full = eighths / 8;
    let rem = eighths % 8;
    let mut s = String::with_capacity(width);
    s.push('[');
    for _ in 0..full {
        s.push('█');
    }
    if rem > 0 {
        s.push(PARTIAL_BLOCKS[rem - 1]);
    }
    let empty = inner.saturating_sub(full + usize::from(rem > 0));
    for _ in 0..empty {
        s.push(' ');
    }
    s.push(']');
    s
}

// Обрезает строку до ширины (по символам, не байтам).
pub fn truncate(s: &str, width: usize) -> String {
    s.chars().take(width).collect()
}

// Форматирует секунды как mm:ss (для часов — h:mm:ss).
pub fn format_time(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

// Всё, что нужно для отрисовки одного кадра.
pub struct RenderState<'a> {
    pub path: &'a str,
    pub entries: &'a [Entry],
    pub selected: usize,
    pub track_name: Option<&'a str>,
    pub paused: bool,
    pub progress: f32,
    pub volume: f32,
    pub cur_secs: u64,
    pub duration_secs: Option<u64>,
    // Одна строка ошибки над полоской прогресса.
    pub error: Option<&'a str>,
}

// Рисует весь экран: заголовок, список, строку трека, ошибку, полоску.
// Размер терминала передаёт вызывающий: если его не удалось получить,
// это ошибка, а не тихая подмена геометрии кадра.
pub fn render<W: Write>(
    out: &mut W,
    strings: &Strings,
    state: &RenderState<'_>,
    size: (u16, u16),
) -> io::Result<()> {
    let (w, h) = (size.0 as usize, size.1 as usize);
    // Минус заголовок, строка трека, строка ошибки и полоска.
    let list_h = h.saturating_sub(4);

    // Заголовок
    queue!(
        out,
        MoveTo(0, 0),
        Print(truncate(&strings.header_with(state.path), w)),
        Clear(ClearType::UntilNewLine)
    )?;

    // Список
    for i in 0..list_h {
        queue!(out, MoveTo(0, i as u16 + 1))?;
        let line = match state.entries.get(i) {
            None if i == 0 => strings.empty_dir.clone(),
            None => String::new(),
            Some(e) if e.is_dir => format!("{}/", e.name),
            Some(e) => e.name.clone(),
        };
        let line = truncate(&line, w);
        if i == state.selected {
            queue!(
                out,
                Print(Attribute::Reverse),
                Print(&line),
                Print(Attribute::Reset),
                Clear(ClearType::UntilNewLine)
            )?;
        } else {
            queue!(out, Print(&line), Clear(ClearType::UntilNewLine))?;
        }
    }

    // Строка текущего трека: название, время 00:00/03:23, громкость
    let track_line = match state.track_name {
        Some(name) => {
            let suffix = if state.paused {
                strings.paused.as_str()
            } else {
                ""
            };
            let time = match state.duration_secs {
                Some(d) => format!("{}/{}", format_time(state.cur_secs), format_time(d)),
                None => format_time(state.cur_secs),
            };
            format!(
                "{}{}{} |  {}  |  {}",
                strings.now_playing,
                name,
                suffix,
                strings.volume_with((state.volume * 100.0).round() as u32),
                time
            )
        }
        None => strings.volume_with((state.volume * 100.0).round() as u32),
    };
    queue!(
        out,
        MoveTo(0, h.saturating_sub(3) as u16),
        Print(truncate(&track_line, w)),
        Clear(ClearType::UntilNewLine)
    )?;

    // Строка ошибки: одна, выделенная, над полоской прогресса.
    // Пустая при отсутствии ошибки — чтобы не оставался мусор.
    queue!(out, MoveTo(0, h.saturating_sub(2) as u16))?;
    match state.error {
        Some(err) => queue!(
            out,
            Print(Attribute::Reverse),
            Print(truncate(&strings.error_line_with(err), w)),
            Print(Attribute::Reset),
            Clear(ClearType::UntilNewLine)
        )?,
        None => queue!(out, Clear(ClearType::UntilNewLine))?,
    }

    // Полоска прогресса
    queue!(
        out,
        MoveTo(0, h.saturating_sub(1) as u16),
        Print(progress_bar(state.progress, w))
    )?;

    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn progress_zero() {
        assert_eq!(progress_bar(0.0, 10), "[        ]");
    }

    #[test]
    fn progress_full() {
        assert_eq!(progress_bar(1.0, 10), "[████████]");
    }

    #[test]
    fn progress_half_even() {
        assert_eq!(progress_bar(0.5, 10), "[████    ]");
    }

    #[test]
    fn progress_zero_width() {
        assert_eq!(progress_bar(0.5, 0), "");
        assert_eq!(progress_bar(0.5, 1), "");
        assert_eq!(progress_bar(0.5, 2), "[]");
    }

    #[test]
    fn progress_clamped() {
        assert_eq!(progress_bar(1.5, 5), "[███]");
        assert_eq!(progress_bar(-0.5, 5), "[   ]");
    }

    #[test]
    fn progress_rounding() {
        // 0.1 * 8 = 0.8 символа = 6.4/8 → округление 6 → '▊'
        assert_eq!(progress_bar(0.1, 10), "[▊       ]");
        // 0.15 * 8 = 1.2 символа = 9.6/8 → 10 восьмушек = 1 полный + 2/8 → '▎'
        assert_eq!(progress_bar(0.15, 10), "[█▎      ]");
        // 0.125 * 8 = 1 символ ровно
        assert_eq!(progress_bar(0.125, 10), "[█       ]");
        // 0.95 * 8 = 7.6 символа = 60.8/8 → 61 восьмушка = 7 полных + 5/8 → '▋'
        assert_eq!(progress_bar(0.95, 10), "[███████▋]");
    }

    #[test]
    fn truncate_by_chars() {
        assert_eq!(truncate("абвгде", 3), "абв");
        assert_eq!(truncate("short", 10), "short");
    }

    #[test]
    fn time_zero() {
        assert_eq!(format_time(0), "00:00");
    }

    #[test]
    fn time_minutes_seconds() {
        assert_eq!(format_time(203), "03:23");
        assert_eq!(format_time(59), "00:59");
        assert_eq!(format_time(600), "10:00");
    }

    #[test]
    fn time_hours() {
        assert_eq!(format_time(3600), "1:00:00");
        assert_eq!(format_time(3661), "1:01:01");
    }

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            name: name.to_owned(),
            path: PathBuf::from(name),
            is_dir,
        }
    }

    #[test]
    fn render_shows_header_entries_track_and_pause() {
        let strings = Strings::default();
        let entries = [entry("sub", true), entry("song.flac", false)];
        let state = RenderState {
            path: "/music",
            entries: &entries,
            selected: 1,
            track_name: Some("song.flac"),
            paused: true,
            progress: 0.5,
            volume: 0.42,
            cur_secs: 65,
            duration_secs: Some(203),
            error: None,
        };
        let mut out = Vec::new();
        render(&mut out, &strings, &state, (80, 24)).expect("отрисовка не должна падать");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Папка: /music"));
        assert!(text.contains("sub/"));
        // Выделенная строка обёрнута в reverse video.
        assert!(text.contains("\u{1b}[7msong.flac\u{1b}[0m"));
        assert!(text.contains("Сейчас играет: song.flac (пауза)"));
        assert!(text.contains("Громкость: 42%"));
        assert!(text.contains("01:05/03:23"));
        assert!(text.contains('['));
        assert!(text.contains(']'));
    }

    #[test]
    fn render_empty_dir_without_track_and_with_error() {
        let strings = Strings::default();
        let state = RenderState {
            path: "/empty",
            entries: &[],
            selected: 0,
            track_name: None,
            paused: false,
            progress: 0.0,
            volume: 1.0,
            cur_secs: 0,
            duration_secs: None,
            error: Some("не удалось открыть файл"),
        };
        let mut out = Vec::new();
        render(&mut out, &strings, &state, (80, 24)).expect("отрисовка не должна падать");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Папка: /empty"));
        assert!(text.contains("\u{1b}[7mПусто\u{1b}[0m"));
        assert!(text.contains("Громкость: 100%"));
        assert!(text.contains("\u{1b}[7mОшибка: не удалось открыть файл\u{1b}[0m"));
        assert!(!text.contains("Сейчас играет"));
    }

    #[test]
    fn render_track_without_duration_shows_only_elapsed() {
        let strings = Strings::default();
        let state = RenderState {
            path: "/music",
            entries: &[],
            selected: 0,
            track_name: Some("live.ogg"),
            paused: false,
            progress: 0.0,
            volume: 0.0,
            cur_secs: 12,
            duration_secs: None,
            error: None,
        };
        let mut out = Vec::new();
        render(&mut out, &strings, &state, (80, 24)).expect("отрисовка не должна падать");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Сейчас играет: live.ogg |  Громкость: 0%  |  00:12"));
    }

    // Ошибка записи в выходной поток не должна теряться.
    #[test]
    fn render_propagates_io_error() {
        struct FailWriter;
        impl Write for FailWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let state = RenderState {
            path: "/music",
            entries: &[],
            selected: 0,
            track_name: None,
            paused: false,
            progress: 0.0,
            volume: 1.0,
            cur_secs: 0,
            duration_secs: None,
            error: None,
        };
        let mut out = FailWriter;
        assert!(render(&mut out, &Strings::default(), &state, (80, 24)).is_err());
    }

    #[test]
    fn truncate_counts_chars_not_bytes() {
        assert_eq!(truncate("привет", 3), "при");
        assert_eq!(truncate("привет", 0), "");
        assert_eq!(truncate("abc", 10), "abc");
    }

    #[test]
    fn format_time_handles_hours_and_boundaries() {
        assert_eq!(format_time(0), "00:00");
        assert_eq!(format_time(59), "00:59");
        assert_eq!(format_time(60), "01:00");
        assert_eq!(format_time(3599), "59:59");
        assert_eq!(format_time(3600), "1:00:00");
        assert_eq!(format_time(3600 * 25 + 61), "25:01:01");
    }

    #[test]
    fn progress_bar_tiny_widths_and_nan() {
        assert_eq!(progress_bar(0.5, 0), "");
        assert_eq!(progress_bar(0.5, 1), "");
        assert_eq!(progress_bar(f32::NAN, 4), "[  ]");
    }
}
