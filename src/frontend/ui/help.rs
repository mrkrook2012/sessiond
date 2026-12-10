//! The help popup (`?` on the session list, `Ctrl-b ?` in a session): every key binding.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

use crate::frontend::state::Screen;
use crate::frontend::ui::theme;
use crate::frontend::ui::widgets::centered;

/// (key, what it does). An empty key starts a new section, titled by the description.
type Entry = (&'static str, &'static str);

const SESSION_LIST: &[Entry] = &[
    ("", "Session list"),
    ("j/k ↑/↓", "move the cursor (g/G: first/last)"),
    ("Enter/o", "open the session"),
    ("n", "new session"),
    ("x/d/Del", "kill the session, or delete the service (asks first)"),
    ("f", "export the session to a file in the current directory"),
    ("r", "refresh the list"),
    ("q", "quit (sessions keep running)"),
    ("", "Systemd services"),
    ("e", "turn the session into a systemd service"),
    ("s", "start / stop the service"),
    ("R", "restart the service"),
    ("a", "enable / disable autostart at login"),
    ("u", "save the service's windows as its layout"),
];

const IN_SESSION: &[Entry] = &[
    ("", "Inside a session: press Ctrl-b, then"),
    ("c", "new window"),
    ("n/p ←/→", "next / previous window"),
    ("1-9", "go to window 1-9"),
    ("x", "kill the window (asks first)"),
    ("d", "detach: back to the list, session keeps running"),
    ("u", "save a service's windows as its layout"),
    ("Ctrl-b", "send Ctrl-b to the program"),
    ("?", "this help"),
    ("", "Scrolling back"),
    ("wheel", "scroll the history"),
    ("Shift+PgUp/PgDn", "scroll a page (Shift+↑/↓: a line)"),
    ("Shift+Home/End", "top of the history / back to live"),
];

pub fn draw(frame: &mut Frame, area: Rect, screen: Screen) {
    // The section for the screen the user is on comes first.
    let sections: [&[Entry]; 2] = match screen {
        Screen::SessionList => [SESSION_LIST, IN_SESSION],
        Screen::Terminal => [IN_SESSION, SESSION_LIST],
    };
    let key_width = sections.iter().flat_map(|s| s.iter()).map(|(k, _)| k.chars().count()).max().unwrap_or(0);

    let mut lines = Vec::new();
    for (key, text) in sections.into_iter().flatten() {
        if key.is_empty() {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(*text, theme::title())));
        } else {
            lines.push(Line::from(vec![
                Span::styled(format!("  {key:<key_width$}  "), theme::key()),
                Span::raw(*text),
            ]));
        }
    }

    let popup = centered(area, 74, lines.len() as u16 + 4);
    frame.render_widget(Clear, popup);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::key())
        .title(Span::styled(" Help ", theme::title()))
        .title_bottom(Line::from(Span::styled(" any key to close ", theme::dim())).centered());
    let inner = block.inner(popup).inner(Margin::new(1, 1));
    frame.render_widget(block, popup);
    frame.render_widget(Paragraph::new(lines), inner);
}
