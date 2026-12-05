use color_eyre::Result;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph, Wrap},
};

use crate::action::Action;
use crate::components::layout::centered_rect;
use crate::components::panel;
use crate::components::style::{bold_fg_span, fg_span};

pub(crate) struct ConfirmDialog {
    pub visible: bool,
    message: String,
    pending_action: Option<Action>,
    dialog_area: Rect,
    confirm_area: Rect,
    cancel_area: Rect,
}

impl ConfirmDialog {
    pub fn new() -> Self {
        Self {
            visible: false,
            message: String::new(),
            pending_action: None,
            dialog_area: Rect::default(),
            confirm_area: Rect::default(),
            cancel_area: Rect::default(),
        }
    }

    pub fn show(&mut self, message: String, action: Action) {
        self.visible = true;
        self.message = message;
        self.pending_action = Some(action);
    }

    pub fn hide(&mut self) {
        self.visible = false;
        self.message.clear();
        self.pending_action = None;
        self.dialog_area = Rect::default();
        self.confirm_area = Rect::default();
        self.cancel_area = Rect::default();
    }

    pub fn handle_key_event(&mut self, key: KeyEvent) -> Result<Option<Action>> {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let action = self.pending_action.take();
                self.hide();
                Ok(action)
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.hide();
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    pub fn handle_mouse_event(&mut self, mouse: MouseEvent) -> Result<Option<Action>> {
        if !self.visible {
            return Ok(None);
        }
        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            let pos = Position::new(mouse.column, mouse.row);
            if self.confirm_area.contains(pos) {
                let action = self.pending_action.take();
                self.hide();
                return Ok(action);
            }
            if self.cancel_area.contains(pos) || !self.dialog_area.contains(pos) {
                self.hide();
                return Ok(None);
            }
        }
        Ok(None)
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect) {
        if !self.visible {
            return;
        }

        let max_width = area.width.saturating_sub(4).max(1);
        let msg_width = Span::raw(self.message.as_str()).width() as u16;
        let desired_width = (msg_width + 6).max(40);
        let width = desired_width.min(max_width);
        let inner_width = width.saturating_sub(2).max(1);
        let msg_lines = msg_width.div_ceil(inner_width).max(1);
        let height = (msg_lines + 4).min(area.height.max(1));
        let rect = centered_rect(area, width, height);
        self.dialog_area = rect;

        // Track approximate clickable zones on the button row (last inner row).
        let btn_row = rect.y + rect.height.saturating_sub(2);
        let mid_x = rect.x + rect.width / 2;
        self.confirm_area = Rect::new(rect.x + 1, btn_row, mid_x.saturating_sub(rect.x + 1), 1);
        self.cancel_area = Rect::new(
            mid_x,
            btn_row,
            (rect.x + rect.width.saturating_sub(1)).saturating_sub(mid_x),
            1,
        );

        frame.render_widget(Clear, rect);

        let lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                &self.message,
                Style::default().add_modifier(Modifier::BOLD),
            )),
            Line::from(vec![
                bold_fg_span(" y", Color::Green),
                Span::raw("/"),
                fg_span("Enter ", Color::Green),
                Span::raw("confirm   "),
                bold_fg_span("n", Color::Red),
                Span::raw("/"),
                fg_span("Esc ", Color::Red),
                Span::raw("cancel"),
            ]),
        ];

        let paragraph = Paragraph::new(lines)
            .centered()
            .wrap(Wrap { trim: false })
            .block(panel::bordered_block(
                " Confirm ".to_string(),
                Color::Yellow,
            ));
        frame.render_widget(paragraph, rect);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_confirm_dialog_accepts_uppercase_y_and_n() {
        let mut dialog = ConfirmDialog::new();
        dialog.show("Test?".to_string(), Action::Quit);
        let action = dialog
            .handle_key_event(KeyEvent::from(KeyCode::Char('Y')))
            .unwrap();
        assert!(matches!(action, Some(Action::Quit)));
        assert!(!dialog.visible);

        dialog.show("Test?".to_string(), Action::Quit);
        let action = dialog
            .handle_key_event(KeyEvent::from(KeyCode::Char('N')))
            .unwrap();
        assert!(action.is_none());
        assert!(!dialog.visible);
    }
}
