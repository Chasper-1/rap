use std::time::Duration;

/// Источник PCM-сэмплов (f32, interleaved) для движка воспроизведения.
pub trait PcmSource: Send {
    fn channels(&self) -> u16;
    fn sample_rate(&self) -> u32;
    fn next_sample(&mut self) -> Option<f32>;
    fn try_seek(&mut self, pos: Duration) -> anyhow::Result<()>;
    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Silent;

    impl PcmSource for Silent {
        fn channels(&self) -> u16 {
            1
        }

        fn sample_rate(&self) -> u32 {
            48000
        }

        fn next_sample(&mut self) -> Option<f32> {
            None
        }

        fn try_seek(&mut self, _pos: Duration) -> anyhow::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn total_duration_defaults_to_none() {
        let mut source = Silent;
        assert_eq!(source.total_duration(), None);
        assert_eq!(source.channels(), 1);
        assert_eq!(source.sample_rate(), 48000);
        assert_eq!(source.next_sample(), None);
        assert!(source.try_seek(Duration::ZERO).is_ok());
    }
}
