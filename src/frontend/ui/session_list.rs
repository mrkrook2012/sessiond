//! The session list: every session and service, with the keys for the selected one.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Paragraph, Row, Table, TableState};

use crate::frontend::session_list::service_keys;
use crate::frontend::state::AppState;
use crate::frontend::ui::theme;
use crate::frontend::ui::widgets::{autostart_span, keybinds, running_span, status_span};
use crate::ipc::protocol::SessionInfo;

pub fn draw(frame: &mut Frame, area: Rect, st: &AppState, now: Instant) {
    let [header, list, status, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(2),
    ])
    .areas(area);

    frame.render_widget(header_line(st), header);
    draw_list(frame, list, st);
    if let Some(span) = status_span(st, now) {
        frame.render_widget(Line::from(vec![Span::raw(" "), span]), status);
    }
    let hint_lines = vec![selected_session_keybinds(st.selected_session()), general_keybinds()];
    frame.render_widget(Paragraph::new(hint_lines), hints);
}

/// " sessiond 1.0.1   3 sessions · 1 service"
fn header_line(st: &AppState) -> Line<'static> {
    let services = st.sessions.iter().filter(|s| s.sysd_data.is_some()).count();
    let sessions = st.sessions.len() - services;
    let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    Line::from(vec![
        Span::styled(format!(" sessiond {} ", crate::VERSION), theme::prefix_idle()),
        Span::styled(
            format!("  {} · {}", plural(sessions, "session"), plural(services, "service")),
            theme::dim(),
        ),
    ])
}

fn draw_list(frame: &mut Frame, area: Rect, st: &AppState) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::dim())
        .title(Span::styled(" Sessions ", theme::title()));

    if st.sessions.is_empty() {
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let empty = Paragraph::new(vec![
            Line::from("No sessions yet."),
            Line::from(vec![
                Span::raw("Press "),
                Span::styled("n", theme::key()),
                Span::raw(" to create one, or "),
                Span::styled("?", theme::key()),
                Span::raw(" for help."),
            ]),
        ])
        .style(theme::dim())
        .centered();
        let middle = Rect { y: inner.y + inner.height.saturating_sub(2) / 2, height: 2.min(inner.height), ..inner };
        frame.render_widget(empty, middle);
        return;
    }

    let name_width = st.sessions.iter().map(|s| s.name.chars().count()).max().unwrap_or(0).max(4);
    let widths = [
        Constraint::Length(name_width as u16),
        Constraint::Length(7),
        Constraint::Length(9),
        Constraint::Length(9),
        Constraint::Min(7),
    ];
    let header = Row::new(["NAME", "TYPE", "STATE", "AUTOSTART", "WINDOWS"]).style(theme::dim());
    let rows = st.sessions.iter().map(session_row);
    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(3)
        .block(block)
        .row_highlight_style(theme::selected())
        .highlight_symbol("▶ ");

    let mut table_state = TableState::default().with_selected(Some(st.session_list_index));
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn session_row(session: &SessionInfo) -> Row<'static> {
    let windows = session.windows_info.len();
    // A stopped service has no windows; "0" there would just be noise.
    let windows = if windows == 0 { Cell::from("") } else { Cell::from(windows.to_string()) };
    match session.sysd_data {
        Some(sysd) => Row::new([
            Cell::from(session.name.clone()),
            Cell::from(Span::styled("service", theme::service())),
            Cell::from(running_span(sysd)),
            Cell::from(autostart_span(sysd)),
            windows,
        ]),
        None => Row::new([
            Cell::from(session.name.clone()),
            Cell::from(Span::styled("session", theme::session())),
            Cell::from(Span::styled("● running", theme::running())),
            Cell::from(Span::styled("-", theme::dim())),
            windows,
        ]),
    }
}

/// The keys that apply to the selected session. Service operations only appear for
/// services, and only those that fit the state shown (see `service_keys`).
fn selected_session_keybinds(session: Option<&SessionInfo>) -> Line<'static> {
    let Some(session) = session else {
        return Line::from(Span::raw(" "));
    };

    let mut binds: Vec<(String, &str)> = Vec::new();
    match session.sysd_data {
        Some(sysd) => {
            if sysd.running {
                binds.push(("Enter".into(), "open"));
            }
            for service_key in service_keys(sysd) {
                binds.push((service_key.key.to_string(), service_key.label));
            }
            if sysd.running {
                binds.push(("u".into(), "save layout"));
            }
        }
        None => {
            binds.push(("Enter".into(), "open"));
            binds.push(("e".into(), "make service"));
        }
    }
    binds.push(("f".into(), "export to file"));
    binds.push(("x".into(), if session.sysd_data.is_some() { "delete service" } else { "kill" }));

    let mut spans = vec![Span::raw(" ")];
    spans.extend(keybinds(binds.iter().map(|(key, label)| (key.as_str(), *label))));
    Line::from(spans)
}

fn general_keybinds() -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    spans.extend(keybinds([("n", "new"), ("j/k", "move"), ("r", "refresh"), ("?", "help"), ("q", "quit")]));
    Line::from(spans).patch_style(theme::dim())
}
