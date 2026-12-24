//! Raw mode, the alternate screen and the mouse, and their way back on exit and on panic.

use std::io::Write;

use crossterm::event::DisableMouseCapture;
use crossterm::execute;

/// Clicks, drags and the wheel, as SGR reports. crossterm's own capture also reports every
/// move of the pointer, which wakes the app for nothing.
const MOUSE_ON: &str = "\x1b[?1002h\x1b[?1006h";

pub fn enter() -> ratatui::DefaultTerminal {
    let terminal = ratatui::init();
    let restore = std::panic::take_hook();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        // The app outlives a panic on a worker thread, and still owns the screen.
        if std::thread::current().id() == ui_thread {
            let _ = execute!(std::io::stdout(), DisableMouseCapture);
            restore(info);
        } else {
            crate::watch::log_file(&format!("✗ {info}"));
        }
    }));
    let mut out = std::io::stdout();
    let _ = out.write_all(MOUSE_ON.as_bytes());
    let _ = out.flush();
    terminal
}

pub fn leave() {
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
}
