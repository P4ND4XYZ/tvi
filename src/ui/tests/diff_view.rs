use super::*;

use crate::{app::Direction, markdown::diff::Document as SemanticDocument};
use crossterm::event::{KeyCode, KeyModifiers};
use ratatui::{
    Terminal,
    backend::TestBackend,
    buffer::Buffer,
    style::{Color, Modifier},
};
use std::{convert::Infallible, error::Error, ops::Range};

struct Demo {
    session: Rc<RefCell<Session>>,
    runtime: Runtime,
    keys: InputQueue,
}

impl Demo {
    fn new(base: &str, work: &str) -> Self {
        Self::with_path(Path::new("working.md"), base, work)
    }

    fn with_path(path: &Path, base: &str, work: &str) -> Self {
        let document = document_from_markdown(path, work.into());
        let mut session = Session::new(document);
        let generation = (session.app.document_id(), session.app.display_epoch());
        let snapshot = Arc::new(DiffSnapshot {
            base: DiffSnapshot::render_base(base),
            difference: SemanticDocument::parse(base).compare(&SemanticDocument::parse(work)),
        });
        assert!(session.app.install_comparison(generation, snapshot));
        let session = Rc::new(RefCell::new(session));
        let (runtime, error) = Runtime::load_from(session.clone(), None);
        assert_eq!(error, None);
        Self {
            session,
            runtime,
            keys: InputQueue::default(),
        }
    }

    fn paint(&self, terminal: &mut Terminal<TestBackend>) -> Result<(), Infallible> {
        terminal.draw(|frame| {
            let mut session = self.session.borrow_mut();
            let document = session.display();
            let comparison = session.app.comparison().cloned();
            let layout = markdown_frame_layout(
                &document,
                comparison.as_deref(),
                frame.area().width,
                session.image_mode,
            );
            session.draw(frame, &layout, &self.runtime);
        })?;
        Ok(())
    }

    fn press(&mut self, width: u16, keys: impl IntoIterator<Item = KeyCode>) {
        let (document, comparison, mode) = {
            let mut session = self.session.borrow_mut();
            (
                session.display(),
                session.app.comparison().cloned(),
                session.image_mode,
            )
        };
        let layout = markdown_frame_layout(&document, comparison.as_deref(), width, mode);
        for key in keys {
            self.keys.dispatch(
                Some(KeyEvent::new(key, KeyModifiers::NONE)),
                &self.session,
                &self.runtime,
                &layout,
                document.document.search_text(),
            );
        }
    }

    fn step(&self, direction: Direction) -> bool {
        self.session.borrow_mut().app.step_comparison(direction)
    }
}

fn row(buffer: &Buffer, xs: Range<u16>, y: u16) -> String {
    xs.map(|x| buffer[(x, y)].symbol()).collect()
}

fn find_row(buffer: &Buffer, xs: Range<u16>, word: &str) -> Option<u16> {
    (0..buffer.area.height.saturating_sub(1)).find(|&y| row(buffer, xs.clone(), y).contains(word))
}

#[test]
fn wraps_each_pane_but_aligns_later_paragraphs_and_table_rows() -> Result<(), Box<dyn Error>> {
    let base = "long replacement spans several lines of the base pane to test paired wrapping\n\nCommon paragraph\n\n| ID | State |\n| - | - |\n| 10 | a long description long enough to wrap the cell |\n| 20 | retained |";
    let work =
        "short\n\nCommon paragraph\n\n| ID | State |\n| - | - |\n| 10 | new |\n| 20 | retained |";
    let demo = Demo::new(base, work);
    let width = 42;
    let mut terminal = Terminal::new(TestBackend::new(width, 24))?;
    demo.paint(&mut terminal)?;
    let buffer = terminal.backend().buffer();
    let split = width - ui::comparison_work_width(width);
    let left = 0..split - 1;
    let right = split..width;
    let continuation = row(buffer, left.clone(), 1);
    assert!(continuation.starts_with("ns several"), "{continuation:?}");
    assert!(row(buffer, right.clone(), 1).trim().is_empty());
    for word in ["Common paragraph", "retained"] {
        let a = find_row(buffer, left.clone(), word).ok_or("missing base text")?;
        let b = find_row(buffer, right.clone(), word).ok_or("missing working text")?;
        assert_eq!(a, b, "{word}");
    }
    // Both sides keep Markdown's table border rather than flattening the table.
    assert!(find_row(buffer, left, "┌").is_some());
    assert!(find_row(buffer, right, "┌").is_some());
    Ok(())
}

#[test]
fn paints_complete_graphemes_and_link_destinations_without_restyling_context()
-> Result<(), Box<dyn Error>> {
    let base = "前 **は**&#x3099; 中 [名前][ref]\n\n# 種別\n\n[ref]: old.md";
    let work = "前 は\u{309a} 中 [名前][ref]\n\n## 種別\n\n[ref]: new.md";
    let demo = Demo::new(base, work);
    let mut terminal = Terminal::new(TestBackend::new(68, 8))?;
    demo.paint(&mut terminal)?;
    let buffer = terminal.backend().buffer();
    let split = 68 - ui::comparison_work_width(68);
    for (range, glyph, label) in [
        (0..split - 1, "は\u{3099}", "o"),
        (split..68, "は\u{309a}", "n"),
    ] {
        let cell = |symbol| {
            let x = range.clone().find(|&x| buffer[(x, 0)].symbol() == symbol);
            x.map(|x| &buffer[(x, 0)])
        };
        let changed = cell(glyph).ok_or("missing combining grapheme")?;
        assert_ne!(changed.bg, Color::Reset);
        assert_eq!(
            changed.modifier.contains(Modifier::BOLD),
            glyph.ends_with('\u{3099}')
        );
        assert_ne!(cell(label).ok_or("missing destination")?.bg, Color::Reset);
        for context in ["前", "名", "("] {
            assert_eq!(cell(context).ok_or("missing context")?.bg, Color::Reset);
        }
    }
    let heading = find_row(buffer, 0..split - 1, "種").ok_or("missing heading")?;
    assert_eq!(find_row(buffer, split..68, "種"), Some(heading));
    assert_eq!(buffer[(split - 1, heading)].symbol(), "~");
    assert_eq!(buffer[(0, heading)].bg, Color::Cyan);
    Ok(())
}

#[test]
fn keeps_independent_styles_when_the_change_count_is_zero_and_returns_to_one_pane()
-> Result<(), Box<dyn Error>> {
    let demo = Demo::new("**same**", "*same*");
    let mut terminal = Terminal::new(TestBackend::new(24, 5))?;
    demo.paint(&mut terminal)?;
    let buffer = terminal.backend().buffer();
    let split = 24 - ui::comparison_work_width(24);
    assert!(buffer[(0, 0)].modifier.contains(Modifier::BOLD));
    assert!(buffer[(split, 0)].modifier.contains(Modifier::ITALIC));
    assert_eq!(buffer[(split - 1, 0)].symbol(), "│");
    assert_eq!(buffer[(0, 0)].bg, Color::Reset);
    assert_eq!(buffer[(split, 0)].bg, Color::Reset);
    assert!(!demo.step(Direction::Forward));
    assert!(demo.session.borrow_mut().app.close_comparison());
    demo.paint(&mut terminal)?;
    let buffer = terminal.backend().buffer();
    assert_eq!(row(buffer, 0..24, 0).trim_end(), "same");
    assert!(buffer[(0, 0)].modifier.contains(Modifier::ITALIC));
    assert!(!demo.step(Direction::Forward));
    Ok(())
}

#[test]
fn visits_a_deletion_without_a_working_cursor_and_keeps_the_stop_on_resize()
-> Result<(), Box<dyn Error>> {
    let mut demo = Demo::new(
        "first\n\nleft only\n\nmiddle\n\nold\n\nlast\n\ntail",
        "first\n\nmiddle\n\nnew\n\nlast\n\ntail",
    );
    let mut terminal = Terminal::new(TestBackend::new(27, 4))?;
    demo.paint(&mut terminal)?;
    demo.press(27, [KeyCode::Char('y'), KeyCode::Char('y')]);
    assert_eq!(
        demo.session.borrow().app.register_contents(),
        Some(("first\n", true))
    );
    assert!(!demo.step(Direction::Backward));
    assert!(demo.step(Direction::Forward));
    for (width, height) in [(27, 4), (19, 3)] {
        terminal.backend_mut().resize(width, height);
        demo.paint(&mut terminal)?;
        let buffer = terminal.backend().buffer();
        let split = width - ui::comparison_work_width(width);
        assert_eq!(row(buffer, 0..split - 1, 0).trim_end(), "left only");
        assert_eq!(buffer[(split - 1, 0)].symbol(), "-");
        assert!(row(buffer, split..width, 0).trim().is_empty());
        assert_eq!(demo.session.cursor_position(BODY_VIEW)?, None);
        use KeyCode::Char;
        demo.press(width, [Char('v'), Char('y'), Char('y')]);
        assert_eq!(demo.session.borrow().app.mode(), Mode::Normal);
        assert_eq!(
            demo.session.borrow().app.register_contents(),
            Some(("first\n", true))
        );
    }
    assert!(demo.step(Direction::Forward));
    demo.paint(&mut terminal)?;
    assert!(find_row(terminal.backend().buffer(), 10..19, "new").is_some());
    assert!(!demo.step(Direction::Forward));
    assert!(demo.step(Direction::Backward));
    demo.paint(&mut terminal)?;
    assert!(!demo.step(Direction::Backward));
    Ok(())
}

#[test]
fn jumps_to_changed_glyphs_late_in_a_wrapped_block_then_to_an_insertion()
-> Result<(), Box<dyn Error>> {
    let prefix = "x".repeat(200);
    let demo = Demo::new(
        &format!("{prefix}old\n\n# Fixed\n\nTail"),
        &format!("{prefix}new\n\n# Fixed\n\n- added item\n\nTail"),
    );
    let width = 42;
    let split = width - ui::comparison_work_width(width);
    let mut terminal = Terminal::new(TestBackend::new(width, 4))?;
    demo.paint(&mut terminal)?;
    assert!(find_row(terminal.backend().buffer(), split..width, "new").is_none());
    assert!(demo.step(Direction::Forward));
    demo.paint(&mut terminal)?;
    assert!(find_row(terminal.backend().buffer(), split..width, "new").is_some());
    assert!(demo.step(Direction::Forward));
    demo.paint(&mut terminal)?;
    let buffer = terminal.backend().buffer();
    let added = find_row(buffer, split..width, "- added item").ok_or("added item out of view")?;
    assert_eq!(buffer[(split - 1, added)].symbol(), "+");
    assert!(row(buffer, 0..split - 1, added).trim().is_empty());
    assert_ne!(buffer[(split, added)].bg, Color::Reset);
    assert!(!demo.step(Direction::Forward));
    Ok(())
}

#[test]
fn either_direction_can_focus_a_single_hunk_only_once() -> Result<(), Box<dyn Error>> {
    for direction in [Direction::Forward, Direction::Backward] {
        let demo = Demo::new("old\n\nunchanged", "new\n\nunchanged");
        let mut terminal = Terminal::new(TestBackend::new(21, 6))?;
        demo.paint(&mut terminal)?;
        assert!(demo.step(direction));
        demo.paint(&mut terminal)?;
        let top = demo.session.borrow().app.top_row();
        assert!(!demo.step(Direction::Forward));
        assert!(!demo.step(Direction::Backward));
        demo.paint(&mut terminal)?;
        assert_eq!(demo.session.borrow().app.top_row(), top);
    }
    Ok(())
}

#[test]
fn a_partially_deleted_paragraph_keeps_its_left_focus_on_resize() -> Result<(), Box<dyn Error>> {
    let prefix = "x".repeat(2000);
    let suffix = "z".repeat(400);
    let demo = Demo::new(
        &format!("{prefix}DELETE{suffix}"),
        &format!("{prefix}{suffix}"),
    );
    let mut terminal = Terminal::new(TestBackend::new(42, 4))?;
    demo.paint(&mut terminal)?;
    assert!(demo.step(Direction::Forward));
    demo.paint(&mut terminal)?;
    assert!(find_row(terminal.backend().buffer(), 0..20, "DELETE").is_some());
    terminal.backend_mut().resize(41, 4);
    demo.paint(&mut terminal)?;
    assert!(find_row(terminal.backend().buffer(), 0..20, "DELETE").is_some());
    assert!(!demo.step(Direction::Forward));
    assert!(!demo.step(Direction::Backward));
    Ok(())
}

#[test]
fn source_line_focus_not_clamped_top_selects_the_initial_previous_hunk()
-> Result<(), Box<dyn Error>> {
    let demo = Demo::new("intro\n\nold\n\nend", "intro\n\nnew\n\nend");
    let width = 37;
    let split = width - ui::comparison_work_width(width);
    let mut terminal = Terminal::new(TestBackend::new(width, 9))?;
    demo.paint(&mut terminal)?;
    demo.session.scroll_to_line(BODY_VIEW, 3)?;
    demo.paint(&mut terminal)?;
    demo.paint(&mut terminal)?;
    assert_eq!(demo.session.borrow().app.top_row(), 0);
    let cursor = demo
        .session
        .cursor_position(BODY_VIEW)?
        .ok_or("no right-hand cursor")?;
    assert!(cursor.x >= split);
    assert!(row(terminal.backend().buffer(), split..width, cursor.y).contains("new"));
    assert!(demo.step(Direction::Backward));
    demo.paint(&mut terminal)?;
    assert!(!demo.step(Direction::Backward));
    assert!(!demo.step(Direction::Forward));
    Ok(())
}

#[test]
fn following_a_working_link_saves_the_departure_position_not_the_open_position()
-> Result<(), Box<dyn Error>> {
    let scratch = tempfile::tempdir()?;
    let source = scratch.path().join("working.md");
    let target = scratch.path().join("next.md");
    fs::write(&target, "followed")?;
    let sections = (0..16)
        .map(|i| format!("[Section {i}](next.md)\n\n"))
        .collect::<String>();
    let mut demo = Demo::with_path(&source, &format!("basis-only\n\n{sections}"), &sections);
    let width = 62;
    let split = width - ui::comparison_work_width(width);
    let mut terminal = Terminal::new(TestBackend::new(width, 5))?;
    demo.paint(&mut terminal)?;
    demo.press(width, [KeyCode::PageDown, KeyCode::PageDown]);
    demo.paint(&mut terminal)?;
    let departure = row(terminal.backend().buffer(), split..width, 0)
        .trim_end()
        .to_owned();
    assert!(departure.starts_with("Section ") && !departure.starts_with("Section 0"));
    let links = demo.session.links(BODY_VIEW)?;
    let label = departure.split(" (").next().ok_or("no label")?;
    let link = links
        .iter()
        .find(|link| link.label == label)
        .ok_or("no working link")?;
    let actual = demo.session.resolve_link(BODY_VIEW, link.id)?;
    assert_eq!(actual, target);
    demo.session.open_file(BODY_VIEW, &actual)?;
    demo.paint(&mut terminal)?;
    assert_eq!(
        row(terminal.backend().buffer(), 0..width, 0).trim_end(),
        "followed"
    );
    assert!(demo.keys.dispatch(
        Some(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)),
        &demo.session,
        &demo.runtime,
        &Layout::empty(),
        "",
    ));
    demo.paint(&mut terminal)?;
    assert!(demo.session.borrow().app.comparison().is_none());
    assert_eq!(
        row(terminal.backend().buffer(), 0..width, 0).trim_end(),
        departure
    );
    Ok(())
}

#[test]
fn input_search_yank_links_and_source_scroll_use_only_the_working_pane()
-> Result<(), Box<dyn Error>> {
    use KeyCode::{Char, Enter};
    let width = 48;
    let mut demo = Demo::new(
        "start\n\n[Foreign](left.md)\n\n[Working](right.md)\n\nend",
        "start\n\n[Working](right.md)\n\nend",
    );
    let mut terminal = Terminal::new(TestBackend::new(width, 10))?;
    demo.paint(&mut terminal)?;
    demo.press(width, "/Foreign".chars().map(Char).chain([Enter]));
    assert!(demo.session.borrow().app.search_selection().is_none());
    demo.press(width, "/Working".chars().map(Char).chain([Enter]));
    assert_eq!(demo.session.borrow().app.search_selection(), Some((1, 1)));
    let links = demo.session.links(BODY_VIEW)?;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].label, "Working");
    assert!(
        demo.session
            .resolve_link(BODY_VIEW, links[0].id)?
            .ends_with("right.md")
    );

    let split = width - ui::comparison_work_width(width);
    demo.press(width, "gg3g".chars().map(Char));
    demo.paint(&mut terminal)?;
    let cursor = demo
        .session
        .cursor_position(BODY_VIEW)?
        .ok_or("missing work cursor")?;
    assert!(cursor.x >= split);
    assert!(row(terminal.backend().buffer(), split..width, cursor.y).contains("Working"));

    demo.session.scroll_to_line(BODY_VIEW, 1)?;
    demo.paint(&mut terminal)?;
    demo.press(width, [Char('V'), Char('j'), Char('y')]);
    assert_eq!(
        demo.session.borrow().app.register_contents(),
        Some(("start\n\n[Working](right.md)\n", true))
    );
    demo.press(width, [Char('p')]);
    assert!(!demo.session.borrow().app.markdown_dirty());
    assert_eq!(demo.session.borrow().app.mode(), Mode::Normal);
    Ok(())
}

#[test]
fn tiny_panes_never_place_the_working_cursor_in_the_left_pane() -> Result<(), Box<dyn Error>> {
    let demo = Demo::new("別\n\n消去\n\n残る", "右\n\n残る");
    let mut terminal = Terminal::new(TestBackend::new(2, 7))?;
    for width in [2, 1, 3, 23] {
        terminal.backend_mut().resize(width, 7);
        demo.paint(&mut terminal)?;
        let cursor = demo
            .session
            .cursor_position(BODY_VIEW)?
            .ok_or("missing work cursor")?;
        assert!((width - ui::comparison_work_width(width)..width).contains(&cursor.x));
    }
    Ok(())
}

#[test]
fn accepts_only_the_current_view_generation_and_restores_its_ordinary_position()
-> Result<(), Box<dyn Error>> {
    let doc = (0..24)
        .map(|i| format!("section {i}\n\n"))
        .collect::<String>();
    let mut demo = Demo::new(&format!("basis-only\n\n{doc}"), &doc);
    let width = 48;
    let mut terminal = Terminal::new(TestBackend::new(width, 6))?;
    let (id, epoch, snapshot) = {
        let mut session = demo.session.borrow_mut();
        let app = &mut session.app;
        let snapshot = app.comparison().cloned().ok_or("missing comparison")?;
        assert!(app.close_comparison());
        (app.document_id(), app.display_epoch(), snapshot)
    };
    demo.paint(&mut terminal)?;
    demo.press(width, [KeyCode::PageDown, KeyCode::PageDown]);
    demo.paint(&mut terminal)?;
    let normal_top = demo.session.borrow().app.top_row();
    assert!(normal_top > 0);
    {
        let mut session = demo.session.borrow_mut();
        assert!(
            !session
                .app
                .install_comparison((id, epoch + 1), snapshot.clone())
        );
        assert!(session.app.comparison().is_none());
        assert!(session.app.install_comparison((id, epoch), snapshot));
    }
    demo.paint(&mut terminal)?;
    demo.press(width, [KeyCode::PageDown]);
    demo.paint(&mut terminal)?;
    assert!(demo.session.borrow_mut().app.close_comparison());
    demo.paint(&mut terminal)?;
    let session = demo.session.borrow();
    assert_eq!(session.app.top_row(), normal_top);
    assert_eq!(
        (session.app.document_id(), session.app.display_epoch()),
        (id, epoch)
    );
    Ok(())
}

#[test]
fn reflows_around_the_same_working_source_in_the_middle_of_a_paragraph()
-> Result<(), Box<dyn Error>> {
    let long = "letters and words that wrap across many rows ".repeat(12);
    let mut demo = Demo::new(&format!("{long}old"), &format!("{long}new"));
    let width = 35;
    let mut terminal = Terminal::new(TestBackend::new(width, 4))?;
    demo.paint(&mut terminal)?;
    demo.press(width, [KeyCode::Down; 9]);
    demo.paint(&mut terminal)?;
    let (source, snapshot) = {
        let session = demo.session.borrow();
        assert!(session.app.top_row() > 1);
        (
            session.app.cursor_source().ok_or("missing source")?,
            session
                .app
                .comparison()
                .cloned()
                .ok_or("missing comparison")?,
        )
    };
    for (width, height) in [(21, 6), (58, 3)] {
        terminal.backend_mut().resize(width, height);
        demo.paint(&mut terminal)?;
        {
            let session = demo.session.borrow();
            assert_eq!(session.app.cursor_source(), Some(source));
            assert!(
                session
                    .app
                    .comparison()
                    .is_some_and(|now| Arc::ptr_eq(now, &snapshot))
            );
        }
        let cursor = demo
            .session
            .cursor_position(BODY_VIEW)?
            .ok_or("missing cursor after resize")?;
        assert!(cursor.x >= width - ui::comparison_work_width(width));
        assert!(cursor.y < height - 1);
    }
    Ok(())
}

#[test]
fn historical_images_and_mermaid_stay_text_while_working_pixels_follow_aligned_rows()
-> Result<(), Box<dyn Error>> {
    for (base, source, diagrams, marker) in [
        (
            "# removed first\n\n![BASE](same.png)\n\nCommon after",
            "![WORK](same.png)\n\nCommon after",
            &[][..],
            "[img] BASE",
        ),
        (
            "# removed first\n\n```mermaid\nflowchart LR\nA-->B\n```\n\nCommon after",
            "```mermaid\nflowchart LR\nA-->C\n```\n\nCommon after",
            &[(0, Some(0))][..],
            "```mermaid",
        ),
    ] {
        assert_aligned_image(base, source, diagrams, marker)?;
    }
    Ok(())
}

fn assert_aligned_image(
    base: &str,
    source: &str,
    diagrams: &[(usize, Option<usize>)],
    marker: &str,
) -> Result<(), Box<dyn Error>> {
    let demo = Demo::new(base, source);
    let resources = TuiMarkdown.resources(source);
    let rendered = TuiMarkdown.render_with_diagrams(source, 0, &resources, diagrams);
    let snapshot = demo
        .session
        .borrow()
        .app
        .comparison()
        .cloned()
        .ok_or("missing comparison")?;
    let loaded = [Some(image::DynamicImage::new_rgb8(32, 48))];
    let mode = ImageMode::Kitty {
        cell_width: 8,
        cell_height: 16,
    };
    let width = 42;
    let mut terminal = Terminal::new(TestBackend::new(width, 12))?;
    let layout = Layout::with_comparison(&snapshot, &rendered, width, &loaded, mode);
    terminal.draw(|frame| {
        demo.session
            .borrow_mut()
            .draw(frame, &layout, &demo.runtime)
    })?;
    let buffer = terminal.backend().buffer();
    let split = width - ui::comparison_work_width(width);
    let left = 0..split - 1;
    let right = split..width;
    let base_image = find_row(buffer, left.clone(), marker).ok_or("missing base fallback")?;
    assert!(base_image > 0);
    assert!(
        row(buffer, right.clone(), base_image).contains('\u{10eeee}'),
        "basis image row {base_image}, working rows {:?}",
        (0..10)
            .map(|y| row(buffer, right.clone(), y))
            .collect::<Vec<_>>(),
    );
    assert!(find_row(buffer, left.clone(), "\u{10eeee}").is_none());
    let common = find_row(buffer, left, "Common after").ok_or("missing base tail")?;
    assert_eq!(find_row(buffer, right, "Common after"), Some(common));
    Ok(())
}
