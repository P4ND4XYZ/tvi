use ratatui::{
    Frame,
    buffer::CellWidth,
    layout::Position,
    style::Style,
    text::{Line, Text},
    widgets::Paragraph,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    app::App,
    colorscheme::{Colorscheme, Group},
};

/// Source-only presentation. Its physical rows never become Markdown anchors.
struct Editor {
    lines: Vec<String>,
    caret: (usize, usize),
}

impl Editor {
    fn new(source: &str, at: usize, columns: usize) -> Self {
        let mut lines = vec![String::new()];
        let mut column = 0;
        let mut caret = (0, 0);
        for (offset, grapheme) in source.grapheme_indices(true).chain([(source.len(), "")]) {
            let eol = matches!(grapheme, "\n" | "\r\n");
            let (glyph, cells) = match grapheme {
                "\t" | "\n" | "\r\n" => ("", 1),
                g if g.chars().any(char::is_control) => ("�", 1),
                g => {
                    let cells = usize::from(g.cell_width());
                    if cells > columns {
                        ("�", 1)
                    } else {
                        (g, cells)
                    }
                }
            };
            let width = cells.max(1);
            // At the edge of a full row, the insertion point needs a cell
            // even when followed by a line break or by EOF.
            if column + width > columns && (!eol && !grapheme.is_empty() || offset == at) {
                lines.push(String::new());
                column = 0;
            }
            if offset == at {
                caret = (lines.len() - 1, column);
            }
            if eol {
                lines.push(String::new());
                column = 0;
            } else if grapheme == "\t" {
                for _ in 0..4 {
                    if column == columns {
                        lines.push(String::new());
                        column = 0;
                    }
                    lines.last_mut().unwrap().push(' ');
                    column += 1;
                }
            } else if !grapheme.is_empty() {
                let row = lines.last_mut().unwrap();
                if cells == 0 {
                    row.push('◌');
                }
                row.push_str(glyph);
                column += width;
            }
        }
        Self { lines, caret }
    }
}

pub(crate) fn draw(
    frame: &mut Frame<'_>,
    app: &App,
    top: &mut usize,
    float_active: bool,
    scheme: &Colorscheme,
) {
    let Some((source, at)) = app.source_insert() else {
        return;
    };
    let body = super::body_area(frame.area(), app.mode());
    if frame.area().is_empty() {
        return;
    }
    let editor = Editor::new(source, at, usize::from(body.width));
    let (row, column) = editor.caret;
    let height = usize::from(body.height);
    *top = (*top).min(editor.lines.len().saturating_sub(height.max(1)));
    if height > 0 {
        *top = (*top).clamp((row + 1).saturating_sub(height), row);
        let lines = editor
            .lines
            .iter()
            .skip(*top)
            .take(height)
            .map(|s| Line::raw(s.as_str()));
        frame.render_widget(
            Paragraph::new(lines.collect::<Text<'_>>())
                .style(scheme.apply(Group::DocumentNormal, Style::default())),
            body,
        );
        if !float_active {
            frame.set_cursor_position(Position::new(
                body.x + column as u16,
                body.y + (row - *top) as u16,
            ));
        }
    }
    super::draw_status(frame, app, body, editor.lines.len(), *top, scheme);
}
