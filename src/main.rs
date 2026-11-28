use rap_engine::AudioEngine;
use std::env;
use std::time::Duration;

// Аргументы командной строки объединяются в путь: rap <путь/к/файлу>.
fn path_from_args(args: &[String]) -> String {
    args.join(" ")
}

// Слот ошибки движка живёт до следующей успешной команды: запоминаем
// каждую новую причину, чтобы не печатать её на каждом опросе статуса.
fn remember_error(seen: &mut Vec<String>, error: Option<String>) {
    if let Some(e) = error
        && !seen.contains(&e)
    {
        seen.push(e);
    }
}

fn joined_errors(seen: &[String]) -> Option<String> {
    (!seen.is_empty()).then(|| seen.join("; "))
}

// Причина из статуса важнее общего сообщения: без неё пользователь не
// узнает, почему именно файл не загрузился.
fn load_error(path: &str, seen: &[String]) -> std::io::Error {
    match joined_errors(seen) {
        Some(e) => std::io::Error::other(format!("Failed to load track: {path}: {e}")),
        None => std::io::Error::other(format!("Failed to load track: {path}")),
    }
}

// Сбой shutdown — ещё одна причина, но он не должен перекрыть основную.
fn remember_shutdown_error(seen: &mut Vec<String>, result: Result<(), impl std::fmt::Display>) {
    if let Err(e) = result {
        remember_error(seen, Some(format!("не удалось остановить движок: {e}")));
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Путь к аудиофайлу передаётся аргументом: rap <путь/к/файлу>
    let args: Vec<String> = env::args().skip(1).collect();
    let path = path_from_args(&args);

    if path.is_empty() {
        return Err(std::io::Error::other("Usage: rap <path-to-audio-file>").into());
    }

    if !std::path::Path::new(&path).exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("File not found: {path}"),
        )
        .into());
    }

    let mut engine = AudioEngine::new()?;

    engine.play(&path)?;

    // Ждём, пока трек начнёт играть (загрузится и не будет пустым)
    let mut seen_errors = Vec::new();
    let mut loaded = false;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        remember_error(&mut seen_errors, engine.error());
        if !engine.is_empty() {
            loaded = true;
            break;
        }
        if !seen_errors.is_empty() {
            // Причина уже известна — ждать оставшиеся секунды бессмысленно.
            break;
        }
    }

    if !loaded {
        remember_shutdown_error(&mut seen_errors, engine.shutdown());
        return Err(load_error(&path, &seen_errors).into());
    }

    // Ждём конца воспроизведения, не теряя ошибок декодирования.
    loop {
        std::thread::sleep(Duration::from_millis(500));
        remember_error(&mut seen_errors, engine.error());
        if engine.is_empty() {
            break;
        }
    }

    remember_shutdown_error(&mut seen_errors, engine.shutdown());
    match joined_errors(&seen_errors) {
        Some(e) => Err(std::io::Error::other(format!("Ошибки воспроизведения {path}: {e}")).into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_args_gives_empty_path() {
        assert_eq!(path_from_args(&[]), "");
    }

    #[test]
    fn args_with_spaces_are_joined() {
        let args = vec!["/tmp/my music".to_string(), "трек.mp3".to_string()];
        assert_eq!(path_from_args(&args), "/tmp/my music трек.mp3");
    }

    #[test]
    fn remember_error_keeps_each_reason_once() {
        let mut seen = Vec::new();
        remember_error(&mut seen, Some("битый файл".into()));
        remember_error(&mut seen, Some("битый файл".into()));
        remember_error(&mut seen, None);
        remember_error(&mut seen, Some("нет устройства".into()));
        assert_eq!(seen, ["битый файл", "нет устройства"]);
        assert_eq!(
            joined_errors(&seen),
            Some("битый файл; нет устройства".into())
        );
        assert_eq!(joined_errors(&[]), None);
    }

    #[test]
    fn shutdown_error_is_added_not_replacing() {
        let mut seen = vec!["битый файл".into()];
        remember_shutdown_error(&mut seen, Err("таймаут"));
        assert_eq!(
            seen,
            ["битый файл", "не удалось остановить движок: таймаут"]
        );
    }

    #[test]
    fn path_from_args_single_and_empty_parts() {
        assert_eq!(path_from_args(&["файл.mp3".to_string()]), "файл.mp3");
        assert_eq!(
            path_from_args(&["".to_string(), "a.mp3".to_string()]),
            " a.mp3"
        );
    }

    #[test]
    fn joined_errors_preserves_order() {
        let seen = vec!["первая".to_string(), "вторая".to_string()];
        assert_eq!(joined_errors(&seen), Some("первая; вторая".into()));
        assert_eq!(joined_errors(&[]), None);
    }

    #[test]
    fn shutdown_ok_adds_nothing() {
        let mut seen = vec!["главная причина".to_string()];
        remember_shutdown_error(&mut seen, Ok::<(), &str>(()));
        assert_eq!(seen, ["главная причина"]);
    }

    #[test]
    fn load_error_includes_engine_reason() {
        let e = load_error("/music/song.mp3", &["не удалось открыть файл".into()]);
        assert!(e.to_string().contains("/music/song.mp3"));
        assert!(e.to_string().contains("не удалось открыть файл"));

        let e = load_error("/music/song.mp3", &[]);
        assert!(e.to_string().contains("/music/song.mp3"));
    }
}
