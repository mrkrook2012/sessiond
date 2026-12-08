//! Inside a session: a tab bar with the windows, the terminal, and a status bar.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::frontend::state::{AppState, InputMode};
use crate::frontend::ui::widgets::{keybinds, status_span};
use crate::frontend::ui::{terminal_layout, theme};

pub fn draw(frame: &mut Frame, area: Rect, st: &AppState, now: Instant) {
    let [tabs, pane, status] = terminal_layout(area);

    draw_tab_bar(frame, tabs, st);
    match &st.terminal_widget {
        Some((_, widget)) => widget.render(pane, frame.buffer_mut()),
        None => {
            // Attached and still waiting for the daemon's reply.
            let message = Paragraph::new(Span::styled("Opening session...", theme::dim())).centered();
            let middle = Rect { y: pane.y + pane.height / 2, height: 1.min(pane.height), ..pane };
            frame.render_widget(message, middle);
        }
    }
    draw_status_bar(frame, status, st, now);
}

/// " name  1 2 3        service ● running · autostart on   ↑ 120 lines "
fn draw_tab_bar(frame: &mut Frame, area: Rect, st: &AppState) {
    frame.render_widget(Paragraph::new("").style(theme::bar()), area);
    let Some(session) = &st.current_session else {
        return;
    };

    let mut left = vec![Span::styled(format!(" {} ", session.name), theme::prefix_idle()), Span::raw(" ")];
    for index in 0..session.windows_info.len() {
        let label = format!(" {} ", index + 1);
        left.push(if index == st.current_window_index {
            Span::styled(label, theme::active_tab())
        } else {
            Span::raw(label)
        });
    }
    frame.render_widget(Paragraph::new(Line::from(left)).style(theme::bar()), area);

    let mut right = Vec::new();
    if let Some(sysd) = session.sysd_data {
        // Only running services can be opened, so the autostart setting is the news here.
        let autostart = if sysd.enabled { "on" } else { "off" };
        right.push(Span::styled(format!("service · autostart {autostart} "), theme::bar_dim()));
    }
    let scrolled = st.current_widget().map_or(0, |widget| widget.scrollback());
    if scrolled > 0 {
        right.push(Span::styled(format!(" ↑ {scrolled} lines (Shift+End: live) "), theme::warning()));
    }
    frame.render_widget(Paragraph::new(Line::from(right)).style(theme::bar()).right_aligned(), area);
}

/// The prefix indicator, then: the prefix keys while Ctrl-b waits for one, otherwise the
/// latest status message, otherwise a hint.
fn draw_status_bar(frame: &mut Frame, area: Rect, st: &AppState, now: Instant) {
    let prefix_pending = matches!(st.input_mode, InputMode::PrefixPending);
    let mut spans = if prefix_pending {
        vec![Span::styled(" Ctrl-b ▸ ", theme::prefix_active()), Span::raw("  ")]
    } else {
        vec![Span::styled(" Ctrl-b ", theme::prefix_idle()), Span::raw("  ")]
    };

    if prefix_pending {
        let mut binds = vec![("c", "new"), ("n/p", "next/prev"), ("1-9", "go to"), ("x", "kill"), ("d", "detach")];
        if st.current_session.as_ref().is_some_and(|s| s.sysd_data.is_some()) {
            binds.push(("u", "save layout"));
        }
        binds.push(("?", "help"));
        spans.extend(keybinds(binds));
    } else if let Some(status) = status_span(st, now) {
        spans.push(status);
    } else {
        let hints = keybinds([("Ctrl-b ?", "help"), ("Ctrl-b d", "detach"), ("wheel", "scroll")]);
        spans.extend(hints.into_iter().map(|span| span.patch_style(theme::bar_dim())));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(theme::bar()), area);
}
