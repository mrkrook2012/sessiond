//! Small pieces both screens use.

use std::time::Instant;

use ratatui::layout::Rect;
use ratatui::text::Span;

use crate::frontend::state::{AppState, StatusKind};
use crate::frontend::ui::theme;
use crate::ipc::protocol::SysdData;

/// A key in a hint bar, followed by what it does.
pub fn keybind(key: &str, label: &str) -> [Span<'static>; 3] {
    [
        Span::styled(key.to_owned(), theme::key()),
        Span::raw(format!(" {label}")),
        Span::raw("   "),
    ]
}

/// Several `keybind`s in a row.
pub fn keybinds<'a>(binds: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<Span<'static>> {
    binds.into_iter().flat_map(|(key, label)| keybind(key, label)).collect()
}

/// "● running" / "○ stopped" for a service.
pub fn running_span(sysd: SysdData) -> Span<'static> {
    if sysd.running {
        Span::styled("● running", theme::running())
    } else {
        Span::styled("○ stopped", theme::dim())
    }
}

/// "on" / "off" for a service's autostart.
pub fn autostart_span(sysd: SysdData) -> Span<'static> {
    if sysd.enabled {
        Span::styled("on", theme::enabled())
    } else {
        Span::styled("off", theme::dim())
    }
}

/// The current status message, coloured by kind, if there is one.
pub fn status_span(st: &AppState, now: Instant) -> Option<Span<'static>> {
    let status = st.status(now)?;
    let span = match status.kind {
        StatusKind::Info => Span::styled(status.text.clone(), theme::info()),
        StatusKind::Pending => Span::styled(status.text.clone(), theme::pending()),
        StatusKind::Error => Span::styled(format!("Error: {}", status.text), theme::error()),
    };
    Some(span)
}

/// A `width` x `height` rectangle in the middle of `area`, shrunk to fit if needed.
pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}
