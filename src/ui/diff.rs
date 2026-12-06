use std::ops::Range;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Text},
    widgets::Paragraph,
};

use crate::{colorscheme::Colorscheme, markdown::tui_markdown::apply_colorscheme};

use super::layout::{
    Layout, Row,
    diff::{Comparison, Kind, columns},
};

const BEFORE: Color = Color::Rgb(86, 35, 47);
const AFTER: Color = Color::Rgb(28, 75, 56);

fn panes(body: Rect) -> (Rect, Rect, Rect) {
    let (base, gutter, work) = columns(body.width);
    (
        Rect {
            width: base,
            ..body
        },
        Rect {
            x: body.x + base,
            width: gutter,
            ..body
        },
        Rect {
            x: body.x + base + gutter,
            width: work,
            ..body
        },
    )
}

pub(super) fn work_area(body: Rect, layout: &Layout<'_>) -> Rect {
    if layout.comparison.is_some() {
        panes(body).2
    } else {
        body
    }
}

fn styled<'a>(mut line: Line<'a>, scheme: &Colorscheme) -> Line<'a> {
    apply_colorscheme(&mut line, scheme);
    line
}

pub(super) fn draw(
    frame: &mut Frame<'_>,
    body: Rect,
    work: &Layout<'_>,
    comparison: &Comparison<'_>,
    top: usize,
    normal: Style,
    scheme: &Colorscheme,
) {
    let (left, gutter, right) = panes(body);
    let base = &comparison.base;
    let visible = top..top + usize::from(body.height);
    if !left.is_empty() {
        let lines = visible.clone().map(|row| {
            let line = comparison
                .display_row(row)
                .and_then(|r| r.base)
                .and_then(|i| base.text().lines.get(i));
            styled(line.cloned().unwrap_or_default(), scheme)
        });
        frame.render_widget(
            Paragraph::new(lines.collect::<Text<'_>>()).style(normal.patch(base.text().style)),
            left,
        );
    }
    if !right.is_empty() {
        let lines = visible.clone().map(|row| {
            styled(
                work.text().lines.get(row).cloned().unwrap_or_default(),
                scheme,
            )
        });
        frame.render_widget(
            Paragraph::new(lines.collect::<Text<'_>>()).style(normal.patch(work.text().style)),
            right,
        );
    }
    for (y, row) in (body.top()..body.bottom()).zip(visible) {
        let Some(at) = comparison.display_row(row) else {
            break;
        };
        let (symbol, color) = match at.kind {
            Kind::Same => ("│", Color::DarkGray),
            Kind::Added => ("+", Color::Green),
            Kind::Removed => ("-", Color::Red),
            Kind::Changed => ("~", Color::Yellow),
        };
        if !gutter.is_empty() {
            frame.buffer_mut()[(gutter.x, y)]
                .set_symbol(symbol)
                .set_fg(color);
        } else if body.width == 1 && at.kind == Kind::Removed && at.work.is_none() {
            // The left pane is hidden at one column, but a deletion remains
            // identifiable without introducing a selectable working cell.
            frame.buffer_mut()[(right.x, y)]
                .set_symbol(symbol)
                .set_fg(color);
        }
        match at.kind {
            Kind::Added if at.work.is_some() => {
                paint_row(frame, right, y, &work.rows()[row], AFTER)
            }
            Kind::Removed => {
                if let Some(row) = at.base {
                    paint_row(frame, left, y, &base.rows()[row], BEFORE);
                }
            }
            Kind::Changed => {
                paint(frame, left, y, at.base_marks.iter().cloned(), BEFORE);
                paint(frame, right, y, at.work_marks.iter().cloned(), AFTER);
            }
            _ => {}
        }
    }
}

fn paint_row(frame: &mut Frame<'_>, pane: Rect, y: u16, row: &Row, color: Color) {
    paint(
        frame,
        pane,
        y,
        row.cells.iter().map(|cell| cell.columns.clone()),
        color,
    );
}

fn paint(
    frame: &mut Frame<'_>,
    pane: Rect,
    y: u16,
    columns: impl IntoIterator<Item = Range<usize>>,
    color: Color,
) {
    for columns in columns {
        let (Ok(start), Ok(end)) = (u16::try_from(columns.start), u16::try_from(columns.end))
        else {
            continue;
        };
        let end = end.min(pane.width);
        if start < end {
            frame.buffer_mut().set_style(
                Rect::new(pane.x + start, y, end - start, 1),
                Style::new().bg(color),
            );
        }
    }
}
