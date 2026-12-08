//! Dialogs drawn over the screen: the new session's name, and yes/no questions.

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use crate::frontend::ui::theme;
use crate::frontend::ui::widgets::{centered, keybinds};

const WIDTH: u16 = 60;

/// An empty bordered box in the middle of the screen, with `title`. Returns the area
/// inside the border.
fn popup_box(frame: &mut Frame, area: Rect, title: &str, height: u16) -> Rect {
    let popup = centered(area, WIDTH, height);
    frame.render_widget(Clear, popup);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::key())
        .title(Span::styled(format!(" {title} "), theme::title()));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    inner.inner(Margin::new(1, 0))
}

pub fn new_session_name(frame: &mut Frame, area: Rect, name: &str, dir: &str) {
    let inner = popup_box(frame, area, "New session", 6);

    let field = format!("> {name}");
    let lines = vec![
        Line::from(Span::styled(format!("Starts in {dir}"), theme::dim())),
        Line::from(Span::styled(field.clone(), theme::title())),
        Line::default(),
        Line::from(keybinds([("Enter", "create"), ("Esc", "cancel")]))
            .patch_style(theme::dim()),
    ];
    let hint = if name.is_empty() { "empty: random name" } else { "" };
    frame.render_widget(Paragraph::new(lines), inner);
    if inner.height > 1 {
        // The real cursor, so it blinks like in any other text field.
        let cursor_x = inner.x + (field.chars().count() as u16).min(inner.width.saturating_sub(1));
        frame.set_cursor_position((cursor_x, inner.y + 1));
        if !hint.is_empty() {
            let hint_area = Rect { x: cursor_x + 1, y: inner.y + 1, width: inner.right().saturating_sub(cursor_x + 1), height: 1 };
            frame.render_widget(Span::styled(hint, theme::dim()), hint_area);
        }
    }
}

pub fn confirm(frame: &mut Frame, area: Rect, prompt: &str) {
    // Enough lines for the prompt wrapped at the popup's width, plus the keys.
    let text_width = usize::from(WIDTH - 4);
    let prompt_lines = prompt.chars().count().div_ceil(text_width).max(1) as u16;
    let inner = popup_box(frame, area, "Are you sure?", prompt_lines + 4);

    let lines = vec![
        Line::from(prompt.to_owned()),
        Line::default(),
        Line::from(keybinds([("y", "yes"), ("any other key", "no")])),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}
