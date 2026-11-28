pub mod audio_engine;
pub mod probe;

pub use audio_engine::{AudioEngine, DecodeErrorSink};
pub use probe::{TrackMeta, probe_duration, probe_duration_result, probe_metadata};
// Реэкспорт tokio, чтобы крейты-потребители (например, TUI)
// не дублировали зависимость и использовали одну версию.
pub use tokio;
