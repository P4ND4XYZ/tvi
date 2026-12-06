use super::*;
use crate::app::Document;

fn keys(app: &mut App, doc: &RenderedMarkdown, width: u16, chars: &str) {
    press(
        &mut Input::default(),
        app,
        doc,
        width,
        chars.chars().map(KeyCode::Char),
    );
}

fn viewer(source: &str, width: u16) -> (App, RenderedMarkdown) {
    let mut app = App::from_test_markdown("body.md".into(), source.into());
    let doc = prepare(&TuiMarkdown, source, width);
    app.reflow(&Layout::at_width(&doc, width), 10);
    (app, doc)
}

#[test]
fn chunk_moves_ignore_punctuation_scripts_and_soft_wraps_but_not_separators() {
    let source = "```\nsrc/app.rs　東京に。\tend\nnext\n```";
    for width in [5, 40] {
        let (mut app, doc) = viewer(source, width);
        for (sequence, at) in [
            ("B", "src"),
            ("w", "/app"),
            ("B", "src"),
            ("vW", "東京"),
            ("W", "end"),
            ("W", "next"),
            ("W", "next"),
            ("B", "end"),
            ("B", "東京"),
            ("B", "src"),
        ] {
            keys(&mut app, &doc, width, sequence);
            assert_eq!(
                app.cursor_source().unwrap().start,
                source.find(at).unwrap(),
                "{sequence}, {width}"
            );
            if let Some(selection) = app.visual_source() {
                assert_eq!(selection.start, source.find("src").unwrap());
            }
        }
    }
}

#[test]
fn chunks_do_not_split_at_a_generated_link_closing_parenthesis() {
    let source = "[label](url)suffix end";
    let (mut app, doc) = viewer(source, 8);
    keys(&mut app, &doc, 8, "W");
    assert_eq!(
        app.cursor_source().unwrap().start,
        source.find("url").unwrap()
    );
    keys(&mut app, &doc, 8, "W");
    assert_eq!(
        app.cursor_source().unwrap().start,
        source.find("end").unwrap()
    );
}

#[test]
fn chunk_motion_extends_line_selection_in_logical_table_order() {
    let source = "| long/path.md next | XYZ |\n|---|---|\n| abc | def |";
    for width in [13, 40] {
        let (mut app, doc) = viewer(source, width);
        for (seq, glyph, in_first_line) in [
            ("VW", "next", true),
            ("W", "XYZ", true),
            ("W", "abc", false),
            ("B", "XYZ", true),
        ] {
            keys(&mut app, &doc, width, seq);
            assert_eq!(
                app.cursor_source().unwrap().start,
                source.find(glyph).unwrap()
            );
            let range = app.visual_source().unwrap();
            assert_eq!(range.start, 0);
            assert_eq!(
                range.end,
                if in_first_line {
                    source.find('\n').unwrap() + 1
                } else {
                    source.len()
                }
            );
        }
    }
}

#[test]
fn normal_search_uses_the_cursor_word_and_repeats_in_its_direction() {
    let source = "app apple my_app App app app";
    let (mut app, doc) = viewer(source, 8);
    let first = 0;
    let middle = source.find(" app app").unwrap() + 1;
    let last = source.rfind("app").unwrap();
    for (seq, at, ordinal) in [
        ("l*", middle, 2),
        ("l#", first, 1),
        ("n", last, 3),
        ("N", first, 1),
    ] {
        keys(&mut app, &doc, 8, seq);
        assert_eq!(app.search_query(), "app");
        assert_eq!(app.search_selection(), Some((ordinal, 3)));
        assert_eq!(app.cursor_source().unwrap().start, at);
    }
    for prompt in ["?", "/", "/app"] {
        press(
            &mut Input::default(),
            &mut app,
            &doc,
            8,
            prompt.chars().map(KeyCode::Char).chain([KeyCode::Enter]),
        );
        assert_eq!(
            app.search_selection().unwrap().1,
            if prompt == "/app" { 5 } else { 3 }
        );
    }
}

#[test]
fn normal_search_uses_the_same_japanese_and_symbol_boundaries_as_word_motion() {
    let source = "東京に:: 東京に:: 東京駅に:::";
    let (mut app, doc) = viewer(source, 8);
    for (sequence, query, count) in [("*", "東京", 2), ("w*", "に", 3), ("w#", ":::", 1)] {
        keys(&mut app, &doc, 8, sequence);
        assert_eq!(app.search_query(), query);
        assert_eq!(app.search_selection().unwrap().1, count);
    }
}

#[test]
fn only_occurrence_and_whitespace_do_not_move_the_cursor() {
    let (mut app, doc) = viewer("only other", 6);
    keys(&mut app, &doc, 6, "l*");
    assert_eq!(app.cursor_source().unwrap().start, 1);
    assert_eq!(app.search_selection(), Some((1, 1)));
    keys(&mut app, &doc, 6, "lllh#"); // back inside the word
    assert_eq!(app.cursor_source().unwrap().start, 3);
    keys(&mut app, &doc, 6, "l#");
    assert_eq!(app.cursor_source().unwrap().start, 4);
    assert_eq!(app.search_query(), "only");
    assert!(app.search_highlights_enabled());
}

#[test]
fn reversed_character_selection_searches_literally_inside_words() {
    let source = "apple app_data apple";
    for (key, at) in [('*', 6), ('#', 15)] {
        let (mut app, doc) = viewer(source, 5);
        keys(&mut app, &doc, 5, &format!("llvhh{key}"));
        assert_eq!(app.mode(), Mode::Normal);
        assert_eq!(app.search_query(), "app");
        assert_eq!(app.search_selection().unwrap().1, 3);
        assert_eq!(app.cursor_source().unwrap().start, at);
    }
}

#[test]
fn overlapping_selected_text_keeps_the_actual_occurrence_highlighted() {
    let (mut app, doc) = viewer("aaa", 10);
    keys(&mut app, &doc, 10, "lvl*");
    assert_eq!(app.search_query(), "aa");
    assert_eq!(app.search_selection(), Some((2, 2)));
    assert_eq!(app.highlights().1.unwrap().bounds, 1..3);
    assert_eq!(app.cursor_source().unwrap().start, 2);
}

#[test]
fn line_selection_drops_only_the_final_lf_and_matches_at_eof() {
    // Unclosed second fence ends at EOF, without a final source newline.
    let source = "```\r\na\r\n\r\n  b  \r\n```\r\n\r\n```\r\na\r\n\r\n  b  ";
    let (mut app, doc) = viewer(source, 3);
    keys(&mut app, &doc, 3, "Vj*");
    assert_eq!(app.mode(), Mode::Normal);
    assert_eq!(app.search_query(), "a\n\n  b  ");
    assert_eq!(app.search_selection(), Some((2, 2)));
    assert_eq!(
        app.cursor_source().unwrap().start,
        source.rfind("a\r").unwrap()
    );
}

#[test]
fn visual_table_search_paints_only_matching_body_cells_in_both_layouts() -> Result<(), Infallible> {
    let source = "| L | M | R |\n|---|---|---|\n| abcdef || XYZ |\n| abcdef || XYZ |";
    for width in [17, 40] {
        let (mut app, doc) = viewer(source, width);
        keys(&mut app, &doc, width, "jV#");
        assert_eq!(app.search_query(), "abcdef\t\tXYZ");
        for (seq, ordinal, at) in [
            ("", 2, source.rfind("abcdef")),
            ("n", 1, source.find("abcdef")),
        ] {
            keys(&mut app, &doc, width, seq);
            assert_eq!(app.mode(), Mode::Normal);
            assert_eq!(app.cursor_source().unwrap().start, at.unwrap());
            assert_eq!(app.search_selection(), Some((ordinal, 2)));
            let mut term = Terminal::new(TestBackend::new(width, 20))?;
            paint(&mut term, &mut app, &doc)?;
            let buffer = term.backend().buffer();
            let mut yellow = Vec::new();
            let mut blue = Vec::new();
            for y in 0..19 {
                for x in 0..width {
                    let cell = &buffer[(x, y)];
                    match cell.bg {
                        Color::Yellow => yellow.push(cell.symbol()),
                        Color::Blue => blue.push(cell.symbol()),
                        _ => (),
                    }
                }
            }
            for glyphs in [&mut blue, &mut yellow] {
                glyphs.sort_unstable();
                assert_eq!(
                    glyphs.concat(),
                    "XYZabcdef",
                    "no borders or alignment padding"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn reload_rebuilds_whole_word_and_selection_matches_on_the_new_layout() {
    for (sequence, count) in [("*", 2), ("vll*", 4)] {
        let (mut app, doc) = viewer("app apple app", 20);
        keys(&mut app, &doc, 20, sequence);
        let next = "apple my_app app app";
        let doc = prepare(&TuiMarkdown, next, 10);
        app.replace_document(Document::new(
            "body.md".into(),
            next.into(),
            "body.md".into(),
            vec![],
        ));
        Document::refresh_reloaded_positions(&mut app, doc.search_text());
        app.reflow(&Layout::at_width(&doc, 10), 10);
        assert_eq!(app.search_query(), "app");
        assert_eq!(app.search_selection().unwrap().1, count);
    }
}
