use std::time::Duration;

pub enum AudioCmd {
    Play {
        path: String,
        channels: u16,
    },
    // Запуск трека СРАЗУ в паузе (источник добавляется уже в паузе,
    // звук не успевает зазвучать) + перемотка к позиции.
    PlayPaused {
        path: String,
        channels: u16,
        seek_secs: u64,
    },
    Stop,
    Pause,
    Resume,
    // Абсолютная перемотка.
    Seek(Duration),
    // Относительная перемотка: сдвиг от ТЕКУЩЕЙ позиции в потоке движка.
    SeekRelative(i64),
    Volume(f32),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn play_keeps_path_and_channels() {
        let cmd = AudioCmd::Play {
            path: "a.flac".into(),
            channels: 2,
        };
        match cmd {
            AudioCmd::Play { path, channels } => {
                assert_eq!(path, "a.flac");
                assert_eq!(channels, 2);
            }
            _ => panic!("ожидали Play"),
        }
    }

    #[test]
    fn play_paused_keeps_path_channels_and_seek() {
        let cmd = AudioCmd::PlayPaused {
            path: "b.opus".into(),
            channels: 1,
            seek_secs: 42,
        };
        match cmd {
            AudioCmd::PlayPaused {
                path,
                channels,
                seek_secs,
            } => {
                assert_eq!(path, "b.opus");
                assert_eq!(channels, 1);
                assert_eq!(seek_secs, 42);
            }
            _ => panic!("ожидали PlayPaused"),
        }
    }

    #[test]
    fn seek_variants_keep_payload() {
        match AudioCmd::Seek(Duration::from_secs(7)) {
            AudioCmd::Seek(pos) => assert_eq!(pos, Duration::from_secs(7)),
            _ => panic!("ожидали Seek"),
        }
        match AudioCmd::SeekRelative(-3) {
            AudioCmd::SeekRelative(delta) => assert_eq!(delta, -3),
            _ => panic!("ожидали SeekRelative"),
        }
    }

    #[test]
    fn simple_variants_match_expected_shape() {
        assert!(matches!(AudioCmd::Stop, AudioCmd::Stop));
        assert!(matches!(AudioCmd::Pause, AudioCmd::Pause));
        assert!(matches!(AudioCmd::Resume, AudioCmd::Resume));
        assert!(matches!(AudioCmd::Volume(0.5), AudioCmd::Volume(v) if v == 0.5));
    }
}
