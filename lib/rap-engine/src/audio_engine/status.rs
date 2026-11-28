use std::time::Duration;

#[derive(Clone, Default)]
pub struct EngineStatus {
    pub position: Duration,
    pub is_paused: bool,
    pub volume: f32,
    pub is_empty: bool,
    // Нефатальная ошибка последней команды (открытие файла, перемотка).
    // Очищается при следующей успешной команде.
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_status_is_zero_and_silent() {
        let status = EngineStatus::default();
        assert_eq!(status.position, Duration::ZERO);
        assert!(!status.is_paused);
        assert!(!status.is_empty);
        assert_eq!(status.volume, 0.0);
        assert_eq!(status.error, None);
    }

    #[test]
    fn clone_is_independent() {
        let original = EngineStatus {
            position: Duration::from_secs(1),
            is_paused: true,
            is_empty: true,
            volume: 0.5,
            error: Some("ошибка".into()),
        };

        let mut copy = original.clone();
        copy.position = Duration::from_secs(2);
        copy.is_paused = false;
        copy.is_empty = false;
        copy.volume = 1.0;
        copy.error = None;

        assert_eq!(original.position, Duration::from_secs(1));
        assert!(original.is_paused);
        assert!(original.is_empty);
        assert_eq!(original.volume, 0.5);
        assert_eq!(original.error.as_deref(), Some("ошибка"));

        assert_eq!(copy.position, Duration::from_secs(2));
        assert!(!copy.is_paused);
        assert!(!copy.is_empty);
        assert_eq!(copy.volume, 1.0);
        assert_eq!(copy.error, None);
    }
}
