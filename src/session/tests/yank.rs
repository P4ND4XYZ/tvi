use super::*;

fn yy(h: &mut EditorHarness) {
    assert!(!h.send(Char('y')));
    h.press([Char('y')]);
}

fn register(h: &EditorHarness) -> Option<(String, bool)> {
    h.session
        .borrow()
        .app
        .register_contents()
        .map(|(text, linewise)| (text.to_owned(), linewise))
}

#[test]
fn visual_yank_covers_source_in_both_directions_without_wraps() {
    for width in [2, 40] {
        for reverse in [false, true] {
            let mut h = EditorHarness::new("a**b**c", width, 2);
            if reverse {
                h.type_chars("llvhh");
            } else {
                h.type_chars("vll");
            }
            let cursor = h.session.borrow().app.cursor_source();
            h.press([Char('y')]);
            assert_eq!(register(&h), Some(("a**b**c".into(), false)));
            assert_eq!(h.mode(), Mode::Normal);
            assert_eq!(h.session.borrow().app.cursor_source(), cursor);
            assert_eq!(h.session.borrow().app.edit_revision(), 0);
            h.press([Char('u')]);
            assert!(!h.session.borrow().app.markdown_dirty());
            assert_eq!(h.session.borrow().app.edit_revision(), 0);
        }
    }
}

#[test]
fn visual_search_still_uses_the_projection_not_the_register() {
    let mut h = EditorHarness::new("a**b**c abc", 40, 6);
    h.type_chars("vlly");
    for (raw, search) in [(false, '*'), (true, '#')] {
        if raw {
            h.toggle_view();
        }
        assert!(!h.send(Char('g')));
        h.type_chars("gvll");
        h.press([Char(search)]);
        assert_eq!(h.mode(), Mode::Normal);
        assert_eq!(
            h.session.borrow().app.search_query(),
            if raw { "a**" } else { "abc" }
        );
        assert_eq!(register(&h), Some(("a**b**c".into(), false)));
    }
}

#[test]
fn characterwise_cut_collects_disjoint_bytes_and_undo_keeps_them() {
    let mut h = EditorHarness::new("a**b**c", 40, 6);
    h.type_chars("vllx");
    assert_eq!(h.source(), "****");
    assert_eq!(register(&h), Some(("abc".into(), false)));
    h.press([Char('u')]);
    assert_eq!(h.source(), "a**b**c");
    assert_eq!(register(&h), Some(("abc".into(), false)));
    h.type_chars("pp");
    assert_eq!(h.source(), "a**b**cabcabc");
    h.type_chars("uu");
    assert_eq!(h.source(), "a**b**c");
}

#[test]
fn successful_deletes_set_kind_but_an_unsafe_cut_does_not_replace_it() {
    for (source, keys, bytes, linewise) in [
        ("abc", "x", "a", false),
        ("**abc**\r\n", "lD", "bc**", false),
        ("**abc**\r\n", "dd", "**abc**\r\n", true),
        ("# title\n\nlast", "Vjx", "# title\n\nlast", true),
    ] {
        let mut h = EditorHarness::new(source, 40, 6);
        if keys == "dd" {
            assert!(!h.send(Char('d')));
            h.press([Char('d')]);
        } else {
            h.type_chars(keys);
        }
        assert_eq!(register(&h), Some((bytes.into(), linewise)));
    }

    let source = "keep\n\n| a | b |\n|---|---|\n| c | d |";
    let mut h = EditorHarness::new(source, 40, 8);
    yy(&mut h);
    h.session.scroll_to_line(BODY_VIEW, 3).unwrap();
    h.draw();
    h.type_chars("vl");
    let selection = h.session.borrow().app.visual_source().unwrap();
    h.press([Char('x')]);
    assert_eq!(h.mode(), Mode::Visual);
    assert_eq!(h.session.borrow().app.visual_source(), Some(selection));
    assert_eq!(h.source(), source);
    assert_eq!(register(&h), Some(("keep\n".into(), true)));
    h.type_chars("yu");
    assert_eq!(register(&h), Some(("a | b".into(), false)));
    assert_eq!(h.session.borrow().app.edit_revision(), 0);
}

#[test]
fn source_visual_line_yank_omits_the_gutter_and_soft_wraps() {
    let mut h = EditorHarness::new("abcdef\r\nz", 5, 5);
    h.toggle_view();
    h.press([Down, Char('V')]);
    assert_eq!(h.row(0), "1 abc");
    assert_eq!(h.row(1), "  def");
    let buffer = h.terminal.backend().buffer();
    for y in 0..3 {
        for x in 0..5 {
            assert_eq!(
                buffer[(x, y)].modifier.contains(Modifier::REVERSED),
                y < 2 && x >= 2,
                "selection at ({x}, {y})"
            );
        }
    }
    h.press([Char('y')]);
    assert_eq!(register(&h), Some(("abcdef\r\n".into(), true)));
}

#[test]
fn linewise_yank_targets_physical_lines_including_real_empty_lines() {
    let mut h = EditorHarness::new("**long long**\r\n\r\nlast", 5, 5);
    yy(&mut h);
    assert_eq!(register(&h), Some(("**long long**\r\n".into(), true)));
    h.toggle_view();
    h.session.scroll_to_line(BODY_VIEW, 2).unwrap();
    h.draw();
    yy(&mut h);
    assert_eq!(register(&h), Some(("\r\n".into(), true)));
    h.type_chars("pp");
    assert_eq!(h.source(), "**long long**\r\n\r\n\r\n\r\nlast");
    h.type_chars("uu");
    assert_eq!(h.source(), "**long long**\r\n\r\nlast");
    h.type_chars("Vjy");
    assert_eq!(register(&h), Some(("\r\nlast".into(), true)));
}

#[test]
fn linewise_put_at_unterminated_eof_keeps_original_ending_and_cursor_line() {
    for source in ["abc", "**abc**"] {
        let mut h = EditorHarness::new(source, 40, 6);
        yy(&mut h);
        h.press([Char('p')]);
        assert_eq!(h.source(), format!("{source}\n{source}"));
        let start = source.len() + 1 + if source.starts_with('*') { 2 } else { 0 };
        assert_eq!(h.session.borrow().app.cursor_source().unwrap().start, start);
        h.press([Char('p')]);
        assert_eq!(h.source(), format!("{source}\n{source}\n{source}"));
        h.type_chars("uu");
        assert_eq!(h.source(), source);
    }
}

#[test]
fn characterwise_put_uses_the_complete_entity_and_last_inserted_grapheme() {
    let mut h = EditorHarness::new("e\u{301}界 &amp;", 40, 6);
    h.type_chars("vly$p");
    assert_eq!(h.source(), "e\u{301}界 &amp;e\u{301}界");
    assert_eq!(
        h.session.borrow().app.cursor_source().unwrap().start,
        h.source().rfind('界').unwrap()
    );
    h.type_chars("pu");
    assert_eq!(h.source(), "e\u{301}界 &amp;e\u{301}界");
    h.press([Char('u')]);
    assert_eq!(h.source(), "e\u{301}界 &amp;");
}

#[test]
fn unset_and_unsafe_put_leave_source_and_undo_untouched() {
    let mut h = EditorHarness::new("A **e**\u{301}", 40, 6);
    h.type_chars("pvy$p");
    assert_eq!(h.source(), "A **e**\u{301}");
    assert_eq!(h.session.borrow().app.edit_revision(), 0);
    assert_eq!(register(&h), Some(("A".into(), false)));
    h.press([Char('u')]);
    assert_eq!(h.session.borrow().app.edit_revision(), 0);
}

#[test]
fn put_is_blocked_in_all_comparison_phases_but_yank_works_on_the_right() {
    let mut h = EditorHarness::new("right", 48, 7);
    h.type_chars("vy");
    let geometry = h.begin_comparison();
    h.press([Char('p')]);
    assert_eq!(h.source(), "right");

    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    yy(&mut h);
    assert_eq!(register(&h), Some(("right".into(), true)));
    h.press([Char('p')]);
    assert_eq!(h.source(), "right");

    h.session.borrow_mut().close_vcs_diff();
    h.press([Char('p')]);
    assert_eq!(h.source(), "right");
    assert!(h.session.borrow_mut().advance_vcs_diff(geometry, true));
    h.draw();
    h.press([Char('p')]);
    assert_eq!(h.source(), "right\nright");
}

#[test]
fn an_unsafe_yank_keeps_the_selection_and_previous_register() {
    let mut h = EditorHarness::new("e\u{301}", 40, 6);
    yy(&mut h);

    // Exercise defensive validation with a layout that presents a byte
    // endpoint inside the current document's source grapheme.
    let stale = Layout::from_source(Arc::new("e".into()), 40);
    let mut state = h.session.borrow_mut();
    state.app.reflow(&stale, 5);
    state.app.place_line_cursor(stale.cursor_for_source_line(0));
    state.apply(Action::StartVisual, &stale, "");
    let selection = state.app.visual_source();
    assert!(selection.is_some());
    state.apply(Action::YankVisual, &stale, "");
    assert_eq!(state.app.mode(), Mode::Visual);
    assert_eq!(state.app.visual_source(), selection);
    assert_eq!(state.app.register_contents(), Some(("e\u{301}", true)));
    assert_eq!(state.app.edit_revision(), 0);
}
