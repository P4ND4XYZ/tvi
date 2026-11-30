use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    widgets::{Block, Borders, Clear},
};

use crate::colorscheme::{Colorscheme, Group};

use super::float::{cell_width, clear_crossing_graphemes, clip, draw_row, single_line};

#[derive(Clone, Copy, Default)]
pub enum Anchor {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Default)]
pub struct Options {
    pub anchor: Option<Anchor>,
    pub border: Option<bool>,
    pub title: Option<String>,
    pub lines: Option<Vec<String>>,
}

pub struct Overlay {
    anchor: Anchor,
    border: bool,
    title: String,
    lines: Vec<String>,
    width: u16,
}

impl Overlay {
    pub fn new(options: Options) -> Self {
        let mut overlay = Self {
            anchor: Anchor::default(),
            border: true,
            title: String::new(),
            lines: Vec::new(),
            width: 0,
        };
        overlay.update(options);
        overlay
    }

    pub fn update(&mut self, options: Options) {
        if let Some(anchor) = options.anchor {
            self.anchor = anchor;
        }
        if let Some(border) = options.border {
            self.border = border;
        }
        if let Some(title) = options.title {
            self.title = single_line(title);
        }
        if let Some(lines) = options.lines {
            self.lines = lines.into_iter().map(single_line).collect();
            self.width = self
                .lines
                .iter()
                .map(|line| cell_width(line))
                .max()
                .unwrap_or(0);
        }
    }

    fn borders(&self, bounds: Rect) -> Borders {
        let min_height = 2 + u16::from(!self.title.is_empty());
        if !self.border || bounds.width < 3 || bounds.height < min_height {
            Borders::NONE
        } else if self.title.is_empty() {
            Borders::LEFT | Borders::RIGHT | Borders::BOTTOM
        } else {
            Borders::ALL
        }
    }

    pub fn area(&self, bounds: Rect) -> Rect {
        let borders = self.borders(bounds);
        let width = self
            .width
            .max(cell_width(&self.title))
            .max(1)
            .saturating_add(if borders.is_empty() { 0 } else { 2 })
            .min(bounds.width);
        let height = u16::try_from(self.lines.len())
            .unwrap_or(u16::MAX)
            .max(1)
            .saturating_add(u16::from(!self.title.is_empty()) + u16::from(!borders.is_empty()))
            .min(bounds.height);
        let x = match self.anchor {
            Anchor::TopLeft | Anchor::BottomLeft => bounds.x,
            Anchor::TopRight | Anchor::BottomRight => bounds.right() - width,
        };
        let y = match self.anchor {
            Anchor::TopLeft | Anchor::TopRight => bounds.y,
            Anchor::BottomLeft | Anchor::BottomRight => bounds.bottom() - height,
        };
        Rect::new(x, y, width, height)
    }

    pub fn draw(&self, frame: &mut Frame<'_>, bounds: Rect, scheme: &Colorscheme) {
        let area = self.area(bounds);
        if area.is_empty() {
            return;
        }
        clear_crossing_graphemes(frame.buffer_mut(), area);
        frame.render_widget(Clear, area);
        let normal = scheme.apply(Group::FloatNormal, Style::default());
        frame.buffer_mut().set_style(area, normal);

        let borders = self.borders(bounds);
        let mut body = area;
        if !borders.is_empty() {
            let style = scheme.apply(Group::FloatBorder, normal);
            let mut block = Block::new()
                .borders(borders)
                .border_style(style)
                .title_style(style);
            if !self.title.is_empty() {
                block = block.title(clip(&self.title, area.width - 2));
            }
            body = block.inner(area);
            frame.render_widget(block, area);
        } else if !self.title.is_empty() {
            draw_row(
                frame,
                area,
                &self.title,
                normal.add_modifier(Modifier::BOLD),
            );
            body.y += 1;
            body.height -= 1;
        }
        for (y, line) in (body.top()..body.bottom()).zip(&self.lines) {
            draw_row(frame, Rect { y, ..body }, line, normal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn overlay_fits_every_corner_and_uses_no_top_border_without_a_title()
    -> Result<(), Box<dyn std::error::Error>> {
        let bounds = Rect::new(1, 1, 9, 4);
        let mut terminal = Terminal::new(TestBackend::new(12, 6))?;
        let scheme = Colorscheme::default();
        for (anchor, x, y) in [
            (Anchor::TopLeft, 1, 1),
            (Anchor::TopRight, 6, 1),
            (Anchor::BottomLeft, 1, 3),
            (Anchor::BottomRight, 6, 3),
        ] {
            let overlay = Overlay::new(Options {
                anchor: Some(anchor),
                lines: Some(vec!["字".into()]),
                ..Options::default()
            });
            assert_eq!(overlay.area(bounds), Rect::new(x, y, 4, 2));
            terminal.draw(|frame| overlay.draw(frame, bounds, &scheme))?;
            let buffer = terminal.backend().buffer();
            assert_eq!(buffer[(x, y)].symbol(), "│");
            assert_eq!(buffer[(x + 1, y)].symbol(), "字");
            assert_eq!(buffer[(x, y + 1)].symbol(), "└");
            assert_eq!(buffer[(x, 5)].symbol(), " ");
        }
        let overlay = Overlay::new(Options {
            title: Some("Title".into()),
            lines: Some(vec!["字".into(), "next".into()]),
            ..Options::default()
        });
        assert_eq!(overlay.area(bounds), Rect::new(3, 1, 7, 4));
        terminal.draw(|frame| overlay.draw(frame, bounds, &scheme))?;
        assert_eq!(terminal.backend().buffer()[(4, 1)].symbol(), "T");
        terminal.backend_mut().resize(2, 2);
        terminal.draw(|frame| overlay.draw(frame, Rect::new(0, 0, 2, 1), &scheme))?;
        assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "T");
        assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), " ");
        Ok(())
    }
}
