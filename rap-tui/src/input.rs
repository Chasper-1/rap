use crossterm::event::{self, Event};
use rap_engine::tokio::sync::mpsc;

use crate::layout::Layout;

// Событие терминала или причина, по которой читать его больше нельзя.
pub type InputResult = Result<Event, String>;

// Канал событий и поток, который их читает.
pub struct EventReader {
    pub rx: mpsc::UnboundedReceiver<InputResult>,
    pub thread: std::thread::JoinHandle<()>,
}

// Запускает отдельный поток чтения событий терминала
// (crossterm::event::read блокирующий) и отдаёт канал событий.
// Символы раскладки сразу приводятся к физическим клавишам QWERTY,
// чтобы `on_key` работал с привязками из конфига.
pub fn spawn_event_reader(layout: Layout) -> EventReader {
    let (tx, rx) = mpsc::unbounded_channel();
    let thread = std::thread::spawn(move || {
        loop {
            match event::read() {
                Ok(event) => {
                    if tx.send(Ok(layout.normalize_event(event))).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    // Сообщаем приложению причину, вместо тихого выхода потока.
                    let _ = tx.send(Err(format!("ошибка чтения терминала: {e}")));
                    break;
                }
            }
        }
    });
    EventReader { rx, thread }
}
