//! Общий канал для ошибок декодирования.
//!
//! Источники живёт внутри rodio, откуда движок уже не может их спросить.
//! Поэтому источник получает клон [`DecodeErrorSink`] при создании и
//! записывает первую ошибку сюда; движок забирает её при публикации статуса
//! и показывает пользователю. Это просто потокобезопасный слот для одного
//! сообщения.

use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct DecodeErrorSink(Arc<Mutex<Option<String>>>);

impl DecodeErrorSink {
    // Запоминаем только первую ошибку: она первая объясняет, почему
    // поток испортился, последующие — обычно её следствия.
    pub fn report(&self, message: impl Into<String>) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(message.into());
        }
    }

    pub fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_first_error_and_clears_on_take() {
        let sink = DecodeErrorSink::default();
        sink.report("первая");
        sink.report("вторая");
        assert_eq!(sink.take().as_deref(), Some("первая"));
        assert_eq!(sink.take(), None);
    }

    #[test]
    fn poisoned_mutex_does_not_hide_decode_error() {
        let sink = DecodeErrorSink::default();
        let poisoner = sink.clone();
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.0.lock().unwrap();
            panic!("отравляем мутекс");
        })
        .join();

        sink.report("причина декодирования");
        assert_eq!(sink.take().as_deref(), Some("причина декодирования"));
    }

    #[test]
    fn clones_share_the_same_slot() {
        let sink = DecodeErrorSink::default();
        let clone = sink.clone();
        sink.report("общий");
        assert_eq!(clone.take().as_deref(), Some("общий"));
        assert_eq!(sink.take(), None);
    }

    #[test]
    fn can_report_after_take() {
        let sink = DecodeErrorSink::default();
        sink.report("первая");
        assert_eq!(sink.take().as_deref(), Some("первая"));
        sink.report("вторая");
        assert_eq!(sink.take().as_deref(), Some("вторая"));
    }
}
