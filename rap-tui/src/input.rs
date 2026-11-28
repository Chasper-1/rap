use crossterm::event::{self, Event};
use rap_engine::tokio::sync::mpsc;

use crate::layout::Layout;

// Запускает отдельный поток чтения событий терминала
// (crossterm::event::read блокирующий) и отдаёт канал событий.
// Символы раскладки сразу приводятся к физическим клавишам QWERTY,
// чтобы `on_key` работал с привязками из конфига.
pub fn spawn_event_reader(layout: Layout) -> mpsc::UnboundedReceiver<Event> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Ok(event) = event::read() {
            if tx.send(layout.normalize_event(event)).is_err() {
                break;
            }
        }
    });
    rx
}
