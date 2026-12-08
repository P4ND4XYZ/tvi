use super::*;
use crossterm::event::KeyCode::{
    self, Backspace, Char, Down, End, Enter, Esc, Home, Left, Right, Up,
};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    style::Modifier,
};

#[path = "edit_files.rs"]
mod edit_files;
#[path = "yank.rs"]
mod yank;

#[test]
fn numbered_jump_centers_the_source_line_without_changing_the_search() {
    let text: String = (1..=20).map(|i| format!("item {i}\n\n")).collect();
    let mut h = EditorHarness::new(&text, 30, 10);
    h.type_chars("/item 2");
    h.press([Enter]);
    let selected = h.session.borrow().app.search_selection();
    assert!(selected.is_some());

    assert!(!h.send(Char('2')));
    assert!(!h.send(Char('1')));
    h.press([Char('g')]);
    assert_eq!(h.cursor(), Position::new(0, 4));
    assert_eq!(h.row(4).trim_end(), "item 11");
    let state = h.session.borrow();
    assert_eq!(state.app.search_query(), "item 2");
    assert_eq!(state.app.search_selection(), selected);
}

#[test]
fn numbered_jump_uses_the_unsaved_source() {
    let mut h = EditorHarness::new("first\nsecond", 30, 6);
    h.toggle_view();
    h.press([Char('O'), Char('x'), Esc]);
    assert_eq!(h.source(), "x\nfirst\nsecond");
    assert!(!h.send(Char('2')));
    h.press([Char('g')]);
    assert_eq!(h.cursor(), Position::new(2, 1));
    assert_eq!(h.row(1).trim_end(), "2 first");
}

#[test]
fn markdown_source_j_stops_on_a_real_empty_line() {
    let mut h = EditorHarness::new("A\n\nB", 40, 5);
    h.press([Char('j')]);
    assert_eq!(
        h.session.borrow().app.cursor_source(),
        Some(SourceSpan { start: 3, end: 4 })
    );
    h.press([Char('k')]);
    h.toggle_view();
    h.press([Char('j')]);
    assert_eq!(h.cursor(), Position::new(2, 1));
}

struct EditorHarness {
    session: Rc<RefCell<Session>>,
    runtime: Runtime,
    terminal: Terminal<TestBackend>,
    keys: InputQueue,
}

impl EditorHarness {
    fn new(text: &str, width: u16, height: u16) -> Self {
        Self::with_document(
            document_from_markdown(Path::new("edit.md"), text.into()),
            width,
            height,
            None,
        )
    }

    fn with_document(document: Document, width: u16, height: u16, init: Option<PathBuf>) -> Self {
        let session = Rc::new(RefCell::new(Session::new(document)));
        let (runtime, error) = Runtime::load_from(session.clone(), init);
        assert_eq!(error, None);
        let mut harness = Self {
            session,
            runtime,
            terminal: Terminal::new(TestBackend::new(width, height)).unwrap(),
            keys: InputQueue::default(),
        };
        harness.draw();
        harness
    }

    fn with_layout<T>(&self, use_layout: impl FnOnce(&Layout<'_>) -> T) -> T {
        let state = self.session.borrow();
        let managed = state.vcs_diff.frame().cloned();
        let ordinary = state
            .drawn_markdown
            .as_ref()
            .map(|(_, layout)| layout.clone());
        drop(state);
        use_layout(
            managed
                .as_ref()
                .map(|frame| &frame.layout)
                .or(ordinary.as_deref())
                .unwrap_or(&Layout::empty()),
        )
    }

    fn draw(&mut self) {
        let session = self.session.clone();
        let term = &mut self.terminal;
        let width = term.backend().buffer().area.width;
        let layout = {
            let mut state = session.borrow_mut();
            if state.app.mode() == Mode::Insert {
                Layout::empty()
            } else if let Some(frame) = state.vcs_diff.frame().cloned() {
                drop(state);
                term.draw(|f| session.borrow_mut().draw(f, &frame.layout, &self.runtime))
                    .unwrap();
                return;
            } else {
                let display = (!state.app.showing_markdown_source()).then(|| state.display());
                let layout = Rc::new(
                    state
                        .markdown_layout(display.as_deref(), width, ImageMode::Text)
                        .unwrap(),
                );
                state.drawn_markdown = Some((state.app.document_id(), layout.clone()));
                drop(state);
                term.draw(|f| session.borrow_mut().draw(f, &layout, &self.runtime))
                    .unwrap();
                return;
            }
        };
        term.draw(|f| session.borrow_mut().draw(f, &layout, &self.runtime))
            .unwrap();
    }

    fn send(&mut self, key: KeyCode) -> bool {
        self.send_event(KeyEvent::new(key, KeyModifiers::NONE))
    }

    fn send_event(&mut self, key: KeyEvent) -> bool {
        if self.session.borrow().edit_files.modal() && !self.session.borrow().edit_files.ready() {
            self.draw();
        }
        let mut keys = std::mem::take(&mut self.keys);
        let matched = self.with_layout(|layout| {
            let drawn = self.session.borrow().shown_confirmation().is_some();
            let (event, fresh) = keys
                .next_event(&self.session, drawn, Duration::ZERO, |request| {
                    Ok(match request {
                        InputRead::Buffered => BufferedInput::Empty,
                        InputRead::Wait(_) => BufferedInput::Event(Event::Key(key)),
                    })
                })
                .unwrap();
            keys.dispatch_event(
                event,
                fresh,
                &self.session,
                &self.runtime,
                layout,
                layout.body_search_text(),
            )
        });
        self.keys = keys;
        self.draw();
        matched
    }

    fn press(&mut self, keys: impl IntoIterator<Item = KeyCode>) {
        for key in keys {
            assert!(self.send(key), "unmatched {key:?}");
        }
    }

    fn type_chars(&mut self, text: &str) {
        self.press(text.chars().map(Char));
    }

    fn source(&self) -> String {
        self.session
            .borrow()
            .app
            .document()
            .markdown()
            .unwrap()
            .text()
            .to_owned()
    }

    fn row(&self, row: u16) -> String {
        let buffer = self.terminal.backend().buffer();
        (0..buffer.area.width)
            .map(|col| buffer[(col, row)].symbol())
            .collect()
    }

    fn mode(&self) -> Mode {
        self.session.borrow().app.mode()
    }

    fn cursor(&mut self) -> Position {
        self.terminal.backend_mut().get_cursor_position().unwrap()
    }

    fn toggle_view(&mut self) {
        self.session.borrow_mut().toggle_markdown_view().unwrap();
        self.draw();
    }

    fn begin_comparison(&self) -> super::super::vcs_diff::Geometry {
        let mut state = self.session.borrow_mut();
        state.vcs_diff.set_launcher(Box::new(|work, cancelled| {
            let (send, rx) = std::sync::mpsc::channel();
            send.send(
                work.compute(|_| Ok(Some("base".into())), &cancelled)
                    .unwrap(),
            )
            .unwrap();
            Ok(rx)
        }));
        state.vcs_diff.draw_inline_for_test();
        assert!(state.open_vcs_diff(Ok(None)).unwrap());
        super::super::vcs_diff::Geometry {
            width: self.terminal.backend().buffer().area.width,
            mode: ImageMode::Text,
        }
    }
}

#[test]
fn toggle_uses_the_current_source_without_changing_edit_or_document_generations() {
    let mut h = EditorHarness::new("**alpha**", 40, 6);
    let epoch = h.session.borrow().app.display_epoch();
    assert_eq!(h.row(0).trim_end(), "alpha");

    h.press([Char('i'), Char('!'), Esc]);
    assert_eq!(h.source(), "**!alpha**");
    assert_eq!(h.row(0).trim_end(), "!alpha");
    // The insert caret is immediately after '!', on the original 'a'.
    let original_cursor = Some(SourceSpan { start: 3, end: 4 });
    assert_eq!(h.session.borrow().app.cursor_source(), original_cursor);
    let revision = h.session.borrow().app.edit_revision();
    h.toggle_view();
    assert_eq!(h.row(0).trim_end(), "1 **!alpha**");
    assert_eq!(h.cursor().x, 5);
    {
        let state = h.session.borrow();
        assert_eq!(state.app.cursor_source(), original_cursor);
        assert!(state.app.markdown_dirty());
        assert_eq!(state.app.edit_revision(), revision);
        assert_eq!(state.app.display_epoch(), epoch);
        assert!(state.prepared.is_none());
    }

    h.press([Char('u'), Char('^'), Char('i'), Char('?')]);
    assert_eq!(h.mode(), Mode::Insert);
    assert_eq!(h.row(0).trim_end(), "?**alpha**");
    h.press([Esc]);
    assert_eq!(h.row(0).trim_end(), "1 ?**alpha**");
    h.press([Char('u')]);
    assert_eq!(h.row(0).trim_end(), "1 **alpha**");
    h.press([Char('^')]);
    h.toggle_view();
    assert_eq!(h.row(0).trim_end(), "alpha");
    assert_eq!(h.cursor().x, 0);
    assert!(!h.session.borrow().app.markdown_dirty());
}

#[test]
fn toggle_reconciles_search_and_rejects_non_normal_modes_without_side_effects() {
    let mut h = EditorHarness::new("**alpha** and **beta**", 40, 6);
    h.type_chars("?**");
    h.press([Enter]);
    assert_eq!(h.session.borrow().app.search_selection(), None);
    h.toggle_view();
    assert_eq!(h.session.borrow().app.search_selection(), Some((1, 4)));
    assert!(h.session.borrow().app.highlights().0.is_empty());
    h.press([Char('n')]);
    assert_eq!(h.session.borrow().app.search_selection(), Some((4, 4)));
    assert_eq!(h.session.borrow().app.highlights().0.len(), 4);

    for key in [Char('v'), Char('i'), Char(':'), Char('/')] {
        h.press([key]);
        let mut state = h.session.borrow_mut();
        state.app.set_notice("original".into());
        let mode = state.app.mode();
        let revision = state.markdown_view_revision;
        assert_ne!(mode, Mode::Normal);
        assert!(!state.toggle_markdown_view().unwrap_err().is_empty());
        assert_eq!(state.app.mode(), mode);
        assert_eq!(state.app.notice(), Some("original"));
        assert_eq!(state.markdown_view_revision, revision);
        drop(state);
        h.press([Esc]);
        assert!(h.row(0).starts_with("1 **alpha**"));
    }

    let mut state = h.session.borrow_mut();
    state.toggle_markdown_view().unwrap();
    state.toggle_markdown_view().unwrap();
    drop(state);
    h.draw();
    assert_eq!(h.session.borrow().app.search_selection().unwrap().1, 4);
    h.toggle_view();
    assert_eq!(h.session.borrow().app.search_query(), "**");
    assert_eq!(h.session.borrow().app.search_selection(), None);
}

#[test]
fn history_and_reload_follow_the_current_markdown_view() {
    let text = "**first**\n\n**second**\n\n**third**\n\n**fourth**";
    let mut h = EditorHarness::new(text, 40, 2);
    h.press([Char('G')]);
    {
        let mut state = h.session.borrow_mut();
        let id = state.app.document_id();
        state.app.open_document(document_from_markdown(
            Path::new("second.md"),
            "**next**".into(),
        ));
        state.archive_markdown(id);
    }
    h.draw();
    h.toggle_view();
    assert_eq!(h.row(0).trim_end(), "1 **next**");
    h.with_layout(|layout| h.session.borrow_mut().apply(Action::JumpBack, layout, ""));
    h.draw();
    assert!(h.row(0).starts_with("7 **fourth**"));
    h.session
        .borrow_mut()
        .install_reloaded_markdown(format!("{text}!"));
    h.draw();
    assert!(h.row(0).starts_with("7 **fourth**!"));
}

#[test]
fn comparison_temporarily_uses_formatted_view_and_closes_to_latest_source() {
    let mut h = EditorHarness::new("**alpha**", 48, 7);
    h.toggle_view();
    let geometry = h.begin_comparison();
    assert!(
        !h.session
            .borrow_mut()
            .toggle_markdown_view()
            .unwrap_err()
            .is_empty()
    );
    h.draw();
    assert_eq!(h.row(0).trim_end(), "1 **alpha**");
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    assert!(h.row(0).starts_with("base"));
    assert_eq!(
        h.row(0).chars().skip(24).collect::<String>().trim_end(),
        "alpha"
    );
    assert!(!h.row(0).contains("**"));
    assert!(
        !h.session
            .borrow_mut()
            .toggle_markdown_view()
            .unwrap_err()
            .is_empty()
    );
    {
        let mut state = h.session.borrow_mut();
        assert!(!state.accept_watched_markdown("**alpha** updated".into()));
        state.close_vcs_diff();
        assert!(!state.toggle_markdown_view().unwrap_err().is_empty());
        assert!(state.advance_vcs_diff(geometry, true));
    }
    h.draw();
    assert_eq!(h.row(0).trim_end(), "1 **alpha** updated");
    assert!(h.session.borrow().vcs_diff.frame().is_none());
    h.toggle_view();
    assert_eq!(h.row(0).trim_end(), "alpha updated");
}

#[test]
fn insert_boundaries_use_original_lines_even_on_a_wrapped_row_and_undo_together() {
    let source = "# ABCDEFGHIJK\r\n\r\nend";
    for (key, expected) in [
        ('i', "# ABCDEFG!HIJK\r\n\r\nend"),
        ('a', "# ABCDEFGH!IJK\r\n\r\nend"),
        ('I', "!# ABCDEFGHIJK\r\n\r\nend"),
        ('A', "# ABCDEFGHIJK!\r\n\r\nend"),
        ('o', "# ABCDEFGHIJK\r\n!\r\n\r\nend"),
        ('O', "!\r\n# ABCDEFGHIJK\r\n\r\nend"),
    ] {
        let mut h = EditorHarness::new(source, 8, 5);
        h.press([Right; 7]);
        assert!(h.cursor().y > 0);
        h.press([Char(key), Char('!'), Esc]);
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.source(), expected, "{key}");
        assert!(h.session.borrow().app.markdown_dirty());
        h.press([Char('u')]);
        assert_eq!(h.source(), source, "{key}");
        assert_eq!(h.session.borrow().app.cursor_source().unwrap().start, 9);
        assert!(!h.session.borrow().app.markdown_dirty());
    }
}

#[test]
fn source_line_insert_keys_can_edit_a_rule_without_a_cursor_cell() {
    for (key, expected) in [
        ('I', "!---\r\n"),
        ('A', "---!\r\n"),
        ('o', "---\r\n!\r\n"),
        ('O', "!\r\n---\r\n"),
    ] {
        let input = "---\r\n";
        let mut h = EditorHarness::new(input, 40, 4);
        assert!(h.session.borrow().app.cursor_source().is_none());
        h.press([Char('x')]);
        assert_eq!(h.source(), input);
        h.press([Char(key)]);
        assert_eq!(h.mode(), Mode::Insert, "{key}");
        h.press([Char('!'), Esc]);
        assert_eq!(h.source(), expected, "{key}");
        h.press([Char('u')]);
        assert_eq!(h.source(), input);
    }
}

#[test]
fn line_insert_targets_the_requested_rule_not_the_first_rule_in_view() {
    let mut h = EditorHarness::new("---\n\n***\n", 40, 6);
    h.session.scroll_to_line(BODY_VIEW, 3).unwrap();
    h.draw();
    assert_eq!(h.session.borrow().app.top_row(), 0);
    h.press([Char('O'), Char('!'), Esc]);
    assert_eq!(h.source(), "---\n\n!\n***\n");
}

#[test]
fn empty_insert_renders_raw_source_scrolls_with_caret_and_returns_near_the_edit() {
    let mut h = EditorHarness::new("", 40, 4);
    h.press([Char('i')]);
    assert!(h.row(3).starts_with("INSERT"));
    assert_eq!(h.cursor(), Position::new(0, 0));
    for line in ["**first**", "**second**", "**third**"] {
        h.type_chars(line);
        h.press([Enter, Enter]);
    }
    h.type_chars("**end!**");
    assert_eq!(h.row(2).trim_end(), "**end!**");
    assert!(h.row(3).contains("[+]"));
    assert_eq!(h.cursor(), Position::new(8, 2));
    h.press([Home, Right, Right, Right, End, Left, Left, Backspace]);
    assert_eq!(h.row(2).trim_end(), "**end**");
    assert_eq!(h.cursor(), Position::new(5, 2));
    h.press([Up, Up, Down, Down]);
    assert_eq!(h.cursor(), Position::new(5, 2));
    h.press([Esc]);
    assert_eq!(h.row(2).trim_end(), "end");
    assert!(h.row(3).starts_with("NORMAL"));
    assert_eq!(h.cursor(), Position::new(2, 2));
    h.press([Char('u')]);
    assert_eq!(h.source(), "");
    assert!(!h.row(3).contains("[+]"));
}

#[test]
fn caret_stays_visible_after_wide_source_wraps_and_resizes() {
    let mut h = EditorHarness::new("あい", 4, 3);
    h.press([Char('A')]);
    assert_eq!(h.row(0).trim_end(), "あ い");
    assert_eq!(h.cursor(), Position::new(0, 1));
    h.press([Left]);
    assert_eq!(h.cursor(), Position::new(2, 0));
    h.terminal.backend_mut().resize(3, 3);
    h.draw();
    assert_eq!(h.cursor(), Position::new(0, 1));
    h.press([Char('!'), Esc]);
    assert_eq!(h.source(), "あ!い");
}

#[test]
fn normal_delete_and_undo_are_per_source_grapheme() {
    let original = "**か\u{3099}👩‍💻Z**";
    let mut h = EditorHarness::new(original, 40, 4);
    h.press([Char('x')]);
    assert_eq!(h.source(), "**👩‍💻Z**");
    h.press([Char('x')]);
    assert_eq!(h.source(), "**Z**");
    h.press([Char('u')]);
    assert_eq!(h.source(), "**👩‍💻Z**");
    h.press([Char('u')]);
    assert_eq!(h.source(), original);
}

#[test]
fn normal_line_deletes_use_original_lines_and_undo_in_both_views() {
    let original = "**ABCDEFGHIJK**\r\n\r\nend";
    for raw in [false, true] {
        for (key, expected) in [('d', "\r\nend"), ('D', "**ABCDEFGH\r\n\r\nend")] {
            let mut h = EditorHarness::new(original, 8, 5);
            h.press([Right; 8]);
            if raw {
                h.toggle_view();
            }
            let before = Some(SourceSpan { start: 10, end: 11 });
            assert_eq!(h.session.borrow().app.cursor_source(), before);
            assert!(h.cursor().y > 0);
            if key == 'd' {
                h.send(Char('d'));
                assert_eq!(h.source(), original, "the first d only starts a sequence");
            }
            h.send(Char(key));
            assert_eq!(h.mode(), Mode::Normal);
            assert_eq!(h.source(), expected, "raw={raw}, {key}");
            assert!(h.session.borrow().app.markdown_dirty());
            h.press([Char('u')]);
            assert_eq!(h.source(), original);
            assert_eq!(h.session.borrow().app.cursor_source(), before);
            assert!(!h.session.borrow().app.markdown_dirty());
            assert_eq!(h.session.borrow().app.showing_markdown_source(), raw);
        }
    }
}

#[test]
fn source_scroll_does_not_repeat_a_number_on_the_first_visible_continuation() {
    let mut h = EditorHarness::new("abcdefghi\nZ", 5, 3);
    h.toggle_view();
    assert_eq!(h.row(0), "1 abc");
    assert_eq!(h.row(1), "  def");

    h.press([Down; 3]);
    assert_eq!(h.row(0), "  ghi");
    assert_eq!(h.row(1), "2 Z  ");
}

#[test]
fn source_resize_keeps_the_cursor_on_the_same_wide_character_with_or_without_numbers() {
    let mut h = EditorHarness::new("ab字cd\nz", 8, 6);
    h.toggle_view();
    h.press([Right; 2]);
    for (width, x, y) in [(8, 4, 0), (5, 2, 1), (2, 0, 1), (8, 4, 0)] {
        h.terminal.backend_mut().resize(width, 6);
        h.draw();
        assert_eq!(h.cursor(), Position::new(x, y), "width {width}");
        assert_eq!(h.terminal.backend().buffer()[(x, y)].symbol(), "字");
        assert_eq!(
            h.session.borrow().app.cursor_source(),
            Some(SourceSpan { start: 2, end: 5 })
        );
    }
}

#[test]
fn source_search_spans_wraps_but_does_not_match_or_highlight_line_numbers() {
    let mut h = EditorHarness::new("abcdef\nz", 5, 5);
    h.toggle_view();
    let before = h.terminal.backend().buffer().clone();
    h.type_chars("/cde");
    h.press([Enter]);
    assert_eq!(h.session.borrow().app.search_selection(), Some((1, 1)));
    let after = h.terminal.backend().buffer();
    for y in 0..3 {
        for x in 0..5 {
            assert_eq!(
                before[(x, y)].style() != after[(x, y)].style(),
                matches!((x, y), (4, 0) | (2 | 3, 1)),
                "highlight at ({x}, {y})"
            );
        }
    }
    h.type_chars("/1");
    h.press([Enter]);
    assert_eq!(h.session.borrow().app.search_selection(), None);
}

#[test]
fn source_line_number_style_is_distinct_from_text_and_independent_of_the_cursor() {
    let mut h = EditorHarness::new("aa\nbb", 10, 4);
    h.toggle_view();
    let style = h.terminal.backend().buffer()[(0, 1)].style();
    assert_ne!(style, h.terminal.backend().buffer()[(2, 1)].style());
    for key in [Down, Up] {
        h.press([key]);
        let buffer = h.terminal.backend().buffer();
        assert_eq!(buffer[(0, 0)].style(), style);
        assert_eq!(buffer[(0, 1)].style(), style);
    }
}

#[test]
fn source_vertical_moves_preserve_the_column_across_wraps_and_empty_lines() {
    let mut h = EditorHarness::new("ABCDEFG\n\n\nWXYZ", 6, 7);
    h.toggle_view();
    h.press([Right, Right]);
    for (key, x, y) in [
        (Char('j'), 4, 1),
        (Down, 2, 2),
        (Char('j'), 2, 3),
        (Down, 4, 4),
        (Up, 2, 3),
        (Char('k'), 2, 2),
        (Up, 4, 1),
    ] {
        h.press([key]);
        assert_eq!(h.cursor(), Position::new(x, y), "{key:?}");
    }
}

#[test]
fn source_character_and_word_motions_do_not_target_empty_line_anchors() {
    let mut h = EditorHarness::new("A\n\n\nB", 40, 6);
    h.toggle_view();
    for (keys, y) in [
        (&[Char('l')][..], 3),
        (&[Char('h')][..], 0),
        (&[Right][..], 3),
        (&[Left][..], 0),
        (&[Char('w')][..], 3),
        (&[Char('b')][..], 0),
        (&[Char('W')][..], 3),
        (&[Char('B')][..], 0),
        (&[Char('h')][..], 0),
        (&[Down, Char('l')][..], 3),
    ] {
        h.press(keys.iter().copied());
        assert_eq!(h.cursor(), Position::new(2, y), "{keys:?}");
    }
    h.press([Up]);
    for find in ['f', 'F'] {
        h.send(Char(find));
        h.press([Char(' ')]);
        assert_eq!(h.cursor(), Position::new(2, 2));
    }
    h.press([Char('h'), Down]);
    assert_eq!(h.cursor(), Position::new(2, 1));
    h.press([Char('*')]);
    assert_eq!(h.cursor(), Position::new(2, 1));
    assert!(h.session.borrow().app.search_query().is_empty());
}

#[test]
fn source_line_selection_highlights_and_deletes_real_empty_lines() {
    for newline in ["\n", "\r\n"] {
        let source = format!("A{newline}{newline}{newline}B");
        let mut h = EditorHarness::new(&source, 40, 6);
        h.toggle_view();
        h.press([Down, Char('v')]);
        assert_eq!(h.mode(), Mode::Normal);
        h.press([Char('V')]);
        assert_eq!(h.mode(), Mode::Visual);
        let end_of_a = 1 + newline.len();
        let end_of_first_blank = end_of_a + newline.len();
        assert_eq!(
            h.session.borrow().app.visual_source(),
            Some(SourceSpan {
                start: end_of_a,
                end: end_of_first_blank,
            })
        );
        let assert_reversed = |h: &EditorHarness, row, selected| {
            let buffer = h.terminal.backend().buffer();
            for x in 0..buffer.area.width {
                assert_eq!(
                    buffer[(x, row)].modifier.contains(Modifier::REVERSED),
                    selected && x == 2,
                    "column {x}, row {row}"
                );
            }
        };
        assert_reversed(&h, 1, true);
        assert_reversed(&h, 2, false);
        h.press([Char('j')]);
        assert_eq!(h.cursor(), Position::new(2, 2));
        assert_reversed(&h, 1, true);
        assert_reversed(&h, 2, true);
        h.press([Up, Char('x')]);
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.source(), format!("A{newline}{newline}B"));
        h.press([Char('u')]);
        assert_eq!(h.source(), source);
    }
}

#[test]
fn source_character_selection_across_an_empty_line_deletes_only_characters() {
    for newline in ["\n", "\r\n"] {
        let mut h = EditorHarness::new(&format!("A{newline}{newline}B"), 40, 6);
        h.toggle_view();
        h.press([Char('v'), Down, Down]);
        let buffer = h.terminal.backend().buffer();
        for x in 0..buffer.area.width {
            assert!(!buffer[(x, 1)].modifier.contains(Modifier::REVERSED));
        }
        h.press([Char('x')]);
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(h.source(), newline.repeat(2));
    }
}

#[test]
fn source_empty_line_allows_dd_and_restores_its_cursor_on_undo_but_ignores_x_and_d() {
    for newline in ["\n", "\r\n"] {
        let source = format!("A{newline}{newline}{newline}B");
        let mut h = EditorHarness::new(&source, 40, 6);
        h.toggle_view();
        h.press([Down, Down, Char('x'), Char('D')]);
        assert_eq!(h.source(), source);
        assert!(!h.session.borrow().app.markdown_dirty());
        h.press([Char('u')]);
        assert_eq!(
            h.session.borrow().app.notice(),
            Some("元に戻せる編集がありません")
        );
        assert_eq!(h.cursor(), Position::new(2, 2));
        h.send(Char('d'));
        h.press([Char('d')]);
        assert_eq!(h.source(), format!("A{newline}{newline}B"));
        h.press([Char('u')]);
        assert_eq!(h.source(), source);
        assert_eq!(h.cursor(), Position::new(2, 2));
        assert!(!h.session.borrow().app.markdown_dirty());
    }
}

#[test]
fn source_empty_line_insert_keys_use_its_original_line() {
    for newline in ["\n", "\r\n"] {
        let source = format!("A{newline}{newline}B");
        for (key, expected) in [
            ('i', format!("A{newline}!{newline}B")),
            ('a', format!("A{newline}!{newline}B")),
            ('I', format!("A{newline}!{newline}B")),
            ('A', format!("A{newline}!{newline}B")),
            ('o', format!("A{newline}{newline}!{newline}B")),
            ('O', format!("A{newline}!{newline}{newline}B")),
        ] {
            let mut h = EditorHarness::new(&source, 40, 6);
            h.toggle_view();
            h.press([Down, Char(key)]);
            assert_eq!(h.mode(), Mode::Insert, "{key}");
            h.press([Char('!'), Esc]);
            assert_eq!(h.source(), expected, "{key}");
        }
    }
}

#[test]
fn normal_line_deletes_stop_at_source_line_boundaries_in_a_joined_paragraph() {
    let original = "first\n**abc**\nlast";
    for (key, expected) in [('d', "first\nlast"), ('D', "first\n**a\nlast")] {
        let mut h = EditorHarness::new(original, 40, 4);
        assert_eq!(h.row(0).trim_end(), "first abc last");
        h.press([Right; 6]);
        assert_eq!(
            h.session.borrow().app.cursor_source(),
            Some(SourceSpan { start: 9, end: 10 })
        );
        if key == 'd' {
            h.send(Char('d'));
        }
        h.send(Char(key));
        assert_eq!(h.source(), expected);
    }
}

#[test]
fn normal_line_deletes_require_a_safe_source_target() {
    for original in ["", "---\n"] {
        let mut h = EditorHarness::new(original, 40, 4);
        assert!(h.session.borrow().app.cursor_source().is_none());
        h.send(Char('d'));
        h.press([Char('d'), Char('D')]);
        assert_eq!(h.source(), original);
        assert!(!h.session.borrow().app.markdown_dirty());
    }

    let original = r"\* tail";
    let mut h = EditorHarness::new(original, 40, 4);
    assert_eq!(h.row(0).trim_end(), "* tail");
    h.press([Char('D')]);
    assert_eq!(h.source(), original);
    h.press([Char('u')]);
    assert_eq!(
        h.session.borrow().app.notice(),
        Some("元に戻せる編集がありません")
    );
}

#[test]
fn append_uses_the_end_of_a_single_decoded_entity() {
    let mut h = EditorHarness::new("&amp; tail", 40, 4);
    h.press([Char('a'), Char('!'), Esc]);
    assert_eq!(h.source(), "&amp;! tail");
    h.press([Char('u')]);
    assert_eq!(h.source(), "&amp; tail");
}

#[test]
fn decoded_entity_is_an_owned_visual_token_but_not_one_source_grapheme() {
    let mut h = EditorHarness::new("&amp; tail", 40, 4);
    h.press([Char('x')]);
    assert_eq!(h.source(), "&amp; tail");
    h.press([Char('v'), Char('x')]);
    assert_eq!(h.source(), " tail");
}

#[test]
fn visual_delete_removes_owned_text_without_removing_delimiters() {
    let original = "**ab** *cd* tail\r\n\r\nlast line\r\n\r\nrest";
    let mut h = EditorHarness::new(original, 8, 6);
    h.press([Char('v'), Right, Right, Right, Right, Char('x')]);
    assert_eq!(h.mode(), Mode::Normal);
    assert_eq!(h.source(), "****** tail\r\n\r\nlast line\r\n\r\nrest");
    h.press([Char('u')]);
    assert_eq!(h.source(), original);
}

#[test]
fn visual_line_delete_includes_original_crlf_and_hidden_lines_inside_selection() {
    let original = "**ab** *cd* tail\r\n\r\nlast line\r\n\r\nrest";
    let mut h = EditorHarness::new(original, 8, 6);
    h.press([Char('V'), Down, Char('x')]);
    assert_eq!(h.source(), "\r\nrest");
    h.press([Char('u')]);
    assert_eq!(h.source(), original);
}

#[test]
fn visual_delete_across_table_cells_refuses_without_leaving_selection() {
    let source = "| Alpha | Beta |\n| --- | --- |\n| a | b |\n";
    let mut h = EditorHarness::new(source, 40, 6);
    h.press([Char('v'), Char('w')]);
    let span = h.session.borrow().app.visual_source().unwrap();
    assert_eq!(&source[span.start..span.end], "Alpha | B");
    h.press([Char('x')]);
    assert_eq!(h.mode(), Mode::Visual);
    assert_eq!(h.session.borrow().app.visual_source(), Some(span));
    assert_eq!(h.source(), source);
    assert!(h.session.borrow().app.notice().is_some());
    h.press([Esc, Char('v'), Char('x')]);
    assert_eq!(h.source(), "| Alpha | eta |\n| --- | --- |\n| a | b |\n");
}

#[test]
fn insert_is_not_a_prompt_or_lua_mapping_mode_and_float_has_priority() {
    let scratch = Scratch::new().unwrap();
    let init = scratch.init(r#"
        local view = tvi.ui.current_view()
        tvi.keymap.set("normal", "x", function() tvi.ui.notify("normal mapping") end)
        tvi.command.add("OpenTestFloat", function()
            view:open_float({lines = {"float"}, on_key = function() tvi.ui.notify("float mapping") end})
        end)
    "#).unwrap();
    let doc = document_from_markdown(Path::new("edit.md"), "body".into());
    let mut h = EditorHarness::with_document(doc, 50, 6, Some(init));
    h.press([Char('x')]);
    assert_eq!(h.session.borrow().app.notice(), Some("normal mapping"));
    h.press([Char('i')]);
    h.type_chars("x:/?u");
    assert_eq!(h.source(), "x:/?ubody");
    assert_eq!(h.session.borrow().app.prompt(), "");
    assert_eq!(h.session.cursor_position(BODY_VIEW).unwrap(), None);
    assert!(h.runtime.run_command("OpenTestFloat").unwrap());
    h.press([Char('i')]);
    assert_eq!(h.source(), "x:/?ubody");
    assert_eq!(h.session.borrow().app.notice(), Some("float mapping"));
    h.press([Esc]);
    assert_eq!(h.mode(), Mode::Insert);
    h.press([Esc]);
    assert_eq!(h.mode(), Mode::Normal);
}

#[test]
fn normal_lua_mapping_toggles_the_same_markdown_handle_in_the_drawn_body() {
    let scratch = Scratch::new().unwrap();
    let init = scratch
        .init(
            r#"
        local doc = tvi.ui.current_view():document()
        tvi.keymap.set("normal", "z", function()
            local ok, err = doc:toggle_markdown_view()
            assert(ok, err)
        end)
    "#,
        )
        .unwrap();
    let assert_body = |h: &EditorHarness, cells: &[Option<&str>]| {
        let buffer = h.terminal.backend().buffer();
        for x in 0..buffer.area.width {
            // A wide glyph covers its continuation column on screen, but TestBackend
            // retains the preceding frame's cell there. Check all other columns.
            if let Some(symbol) = cells.get(usize::from(x)).copied().unwrap_or(Some(" ")) {
                assert_eq!(buffer[(x, 0)].symbol(), symbol, "body column {x}");
            }
        }
    };
    for (source, formatted, raw) in [
        (
            "**字**",
            &[Some("字"), None][..],
            &[
                Some("1"),
                Some(" "),
                Some("*"),
                Some("*"),
                Some("字"),
                None,
                Some("*"),
                Some("*"),
            ][..],
        ),
        (
            "**x**",
            &[Some("x")][..],
            &[
                Some("1"),
                Some(" "),
                Some("*"),
                Some("*"),
                Some("x"),
                Some("*"),
                Some("*"),
            ][..],
        ),
    ] {
        let doc = document_from_markdown(Path::new("edit.md"), source.into());
        let mut h = EditorHarness::with_document(doc, 40, 6, Some(init.clone()));
        assert_body(&h, formatted);
        for body in [raw, formatted] {
            h.press([Char('z')]);
            assert_body(&h, body);
            assert_eq!(h.source(), source);
            assert!(!h.session.borrow().app.markdown_dirty());
            assert_eq!(h.session.borrow().app.notice(), None);
        }
    }
}

#[test]
fn normal_lua_prefix_wins_but_failed_prefix_replays_into_insert() {
    let scratch = Scratch::new().unwrap();
    let init = scratch
        .init(
            r#"
        tvi.keymap.set("normal", "ii", function() tvi.ui.notify("normal sequence") end)
    "#,
        )
        .unwrap();
    let doc = document_from_markdown(Path::new("edit.md"), "body".into());
    let mut h = EditorHarness::with_document(doc, 50, 6, Some(init));
    assert!(!h.send(Char('i')));
    h.press([Char('i')]);
    assert_eq!(h.mode(), Mode::Normal);
    assert_eq!(h.session.borrow().app.notice(), Some("normal sequence"));

    assert!(!h.send(Char('i')));
    h.press([Char('z')]);
    assert_eq!(h.mode(), Mode::Insert);
    let replay = h.keys.pop_replayed().unwrap();
    assert_eq!(replay.code, Char('z'));
    h.press([replay.code, Esc]);
    assert_eq!(h.source(), "zbody");
}

#[test]
fn markdown_indexes_and_saved_baseline_follow_distinct_lifetimes() {
    let original = "[old](old.md)";
    let mut h = EditorHarness::new(original, 60, 6);
    let (document, link) = {
        let state = h.session.borrow();
        (state.app.document_id(), state.app.links()[0].id)
    };
    h.type_chars("/new");
    h.press([Enter, Char('A')]);
    h.type_chars(" [new](new.md) ![caption](pic.png)");
    h.press([Esc]);
    {
        let mut state = h.session.borrow_mut();
        let app = &mut state.app;
        assert_eq!(app.document_id(), document);
        assert!(app.resolve_link(link).is_err());
        assert_eq!(app.links()[1].target, "new.md");
        assert_eq!(app.search_selection().unwrap().1, 2);
        assert_eq!(
            app.document().markdown().unwrap().resources().image_count,
            1
        );
        assert_eq!(app.markdown_saved_text(), Some(original));
        app.mark_markdown_saved();
        assert!(!app.markdown_dirty());
    }
    h.press([Char('u')]);
    assert_eq!(h.source(), original);
    assert!(h.session.borrow().app.markdown_dirty());
}

#[test]
fn visual_delete_does_not_remove_escape_or_math_syntax() {
    for source in [r"\* x", "$value$"] {
        let mut h = EditorHarness::new(source, 40, 6);
        h.press([Char('v'), Char('x')]);
        assert_eq!(h.source(), source);
        assert_eq!(h.mode(), Mode::Visual);
    }
}

#[test]
fn watched_reload_does_not_overwrite_dirty_source_and_updates_the_clean_baseline() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("edit.md");
    fs::write(&path, "body").unwrap();
    let doc = read_document(&path).unwrap();
    let mut h = EditorHarness::with_document(doc, 40, 6, None);
    h.press([Char('x')]);
    fs::write(path, "external").unwrap();
    let now = Instant::now();
    let mut reload = watch::Reload::default();
    let epoch = h.session.borrow().app.display_epoch();
    reload.queue_change_for_test(epoch, now);
    assert!(reload.poll(&mut h.session.borrow_mut(), now, false));
    assert_eq!(h.source(), "ody");
    assert_eq!(h.session.borrow().app.markdown_saved_text(), Some("body"));
    h.press([Esc]);
    h.press([Char('u')]);
    assert!(reload.poll(&mut h.session.borrow_mut(), now, false));
    h.draw();
    assert_eq!(h.source(), "external");
    assert_eq!(
        h.session.borrow().app.markdown_saved_text(),
        Some("external")
    );
    h.press([Char('u')]);
    assert_eq!(h.source(), "external");
}

#[test]
fn comparison_is_read_only_while_opening_showing_and_closing() {
    let assert_line_deletes_blocked = |h: &mut EditorHarness| {
        h.send(Char('d'));
        for key in ['d', 'D'] {
            h.press([Char(key)]);
            assert_eq!(
                h.session.borrow().app.notice(),
                Some("このビューは編集できません")
            );
            assert_eq!(h.source(), "before!");
            assert!(!h.session.borrow().app.markdown_dirty());
        }
    };
    let mut h = EditorHarness::new("before", 48, 7);
    h.press([Char('A'), Char('!'), Esc]);
    h.session.borrow_mut().app.mark_markdown_saved();
    let geometry = h.begin_comparison();
    assert_line_deletes_blocked(&mut h);
    h.type_chars("iaIAoOxu");
    for command in [":w", ":e!"] {
        h.type_chars(command);
        h.press([Enter]);
        assert_eq!(
            h.session.borrow().app.notice(),
            Some("このビューは編集できません")
        );
    }
    assert_eq!(h.mode(), Mode::Normal);
    assert_eq!(h.source(), "before!");
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    assert_line_deletes_blocked(&mut h);
    h.type_chars(":e!");
    h.press([Enter]);
    assert_eq!(
        h.session.borrow().app.notice(),
        Some("このビューは編集できません")
    );
    h.press([Char('v'), Char('x')]);
    let span = h.session.borrow().app.visual_source().unwrap();
    assert_eq!(h.source(), "before!");
    h.session.borrow_mut().close_vcs_diff();
    h.press([Char('x')]);
    assert_eq!(h.session.borrow().app.visual_source(), Some(span));
    assert_eq!(h.source(), "before!");
    h.press([Esc, Char('u')]);
    assert_eq!(h.source(), "before!");
    assert_line_deletes_blocked(&mut h);
    h.type_chars(":w");
    h.press([Enter]);
    assert_eq!(
        h.session.borrow().app.notice(),
        Some("このビューは編集できません")
    );
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    h.press([Char('u')]);
    assert_eq!(h.source(), "before");
}

#[test]
fn managed_frame_after_closing_diff_does_not_survive_source_changes() {
    for (keys, expected) in [
        (&[Char('u')][..], "before"),
        (&[Char('x')][..], "efore!"),
        (&[Char('A'), Char('?'), Esc][..], "before!?"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("edit.md");
        fs::write(&path, "before").unwrap();
        let mut h = EditorHarness::with_document(read_document(&path).unwrap(), 48, 7, None);
        h.press([Char('A'), Char('!'), Esc]);
        h.type_chars(":w");
        h.press([Enter]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "before!");
        let geometry = h.begin_comparison();
        assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
        h.draw();
        h.session.borrow_mut().close_vcs_diff();
        assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
        h.draw();
        assert!(h.session.borrow().vcs_diff.frame().is_some());
        assert_eq!(h.row(0).trim_end(), "before!");

        h.press(keys.iter().copied());
        let now = Instant::now();
        let mut reload = watch::Reload::default();
        {
            let mut state = h.session.borrow_mut();
            reload.queue_change_for_test(state.app.display_epoch(), now);
            assert_eq!(
                poll_markdown_handoff(&mut state, &mut reload, now, false, |_| Ok(Some(geometry)))
                    .unwrap(),
                (false, false)
            );
        }
        assert_eq!(h.row(0).trim_end(), expected, "{keys:?}");
        assert_eq!(h.source(), expected);
    }
}

#[test]
fn replacing_markdown_after_diff_close_retires_the_managed_frame() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("edit.md");
    fs::write(&path, "before").unwrap();
    let mut h = EditorHarness::with_document(read_document(&path).unwrap(), 48, 7, None);
    let geometry = h.begin_comparison();
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    h.session.borrow_mut().close_vcs_diff();
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    assert!(h.session.borrow().vcs_diff.frame().is_some());

    fs::write(&path, "external").unwrap();
    h.type_chars(":e!");
    h.press([Enter]);
    assert!(h.session.borrow().vcs_diff.frame().is_none());
    assert_eq!(h.row(0).trim_end(), "external");
}
