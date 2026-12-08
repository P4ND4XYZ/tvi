use super::*;
use std::sync::Arc;

fn source_rows(source: &str, width: u16, height: u16) -> Vec<String> {
    let mut app = App::from_test_markdown("test.md".into(), source.into());
    let layout = Layout::from_source(Arc::new(source.into()), width);
    app.reflow(&layout, usize::from(height));
    let mut terminal = Terminal::new(TestBackend::new(width, height + 1)).unwrap();
    terminal
        .draw(|frame| draw(frame, &app, &layout, false, None, &Colorscheme::default()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn numbers_start_only_real_source_lines() {
    assert_eq!(source_rows("abcdef\nx", 5, 3), ["1 abc", "  def", "2 x  "]);
    for raw in ["a\n\nb", "a\n\nb\n", "a\r\n\r\nb\r\n"] {
        assert_eq!(source_rows(raw, 4, 4), ["1 a ", "2   ", "3 b ", "    "]);
    }
    assert_eq!(source_rows("", 4, 1), ["    "]);
    assert_eq!(source_rows("\n", 4, 2), ["1   ", "    "]);
}

#[test]
fn number_width_depends_on_last_real_line_and_leaves_room_for_text() {
    let nine = "x\n".repeat(9);
    assert_eq!(source_rows(&nine, 4, 1), ["1 x "]);
    let ten = nine + "end";
    let rows = source_rows(&ten, 4, 12);
    assert_eq!(rows[0], " 1 x");
    assert_eq!(&rows[8..], [" 9 x", "10 e", "   n", "   d"]);
    let narrow = source_rows(&ten, 3, 10);
    assert_eq!(narrow[0], "x  ");
    assert_eq!(narrow[9], "end");
}
