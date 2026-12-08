use super::*;

#[derive(Default)]
struct Clipboard {
    writes: Vec<String>,
    fail_next: bool,
}

impl clipboard::ClipboardWriter for Rc<RefCell<Clipboard>> {
    fn write_text(&mut self, text: &str) -> Result<(), String> {
        let mut state = self.as_ref().borrow_mut();
        if std::mem::take(&mut state.fail_next) {
            return Err("クリップボードは使用中です".into());
        }
        state.writes.push(text.into());
        Ok(())
    }
}

#[test]
fn visual_y_copies_to_clipboard_only_after_success() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new()?;
    let path = scratch.0.join("copy.md");
    fs::write(&path, "**あいう**\r\n\r\n末尾")?;
    let session = Rc::new(RefCell::new(Session::new(read_document(&path)?)));
    let clipboard = Rc::new(RefCell::new(Clipboard::default()));
    session.borrow_mut().clipboard = Box::new(clipboard.clone());
    let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(scratch.init("")?));
    assert_eq!(diagnostic, None);
    let display = session.borrow_mut().display();
    // One glyph per row, one visible row: the copied range extends off screen.
    let layout = Layout::at_width(&display.document, 2);
    session.borrow_mut().app.reflow(&layout, 1);
    let mut keys = InputQueue::default();
    let mut press = |key| {
        assert!(keys.dispatch(
            Some(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE)),
            &session,
            &runtime,
            &layout,
            display.document.search_text(),
        ));
    };

    press('l');
    press('v');
    press('h');
    let cursor = session.borrow().app.cursor_source();
    let range = session.borrow().app.visual_source();
    clipboard.borrow_mut().fail_next = true;
    press('y');
    assert_eq!(session.borrow().app.mode(), Mode::Visual);
    assert_eq!(session.borrow().app.visual_source(), range);
    assert_eq!(session.borrow().app.cursor_source(), cursor);
    assert_eq!(
        session.borrow().app.notice(),
        Some("クリップボードは使用中です")
    );
    assert!(clipboard.borrow().writes.is_empty());

    press('y');
    assert_eq!(clipboard.borrow().writes, ["あい"]);
    assert_eq!(session.borrow().app.mode(), Mode::Normal);
    assert_eq!(session.borrow().app.visual_source(), None);
    assert_eq!(session.borrow().app.cursor_source(), cursor);
    assert_eq!(session.borrow().app.notice(), None);

    press('V');
    press('y');
    assert_eq!(clipboard.borrow().writes, ["あい", "あいう\n"]);
    press('V');
    press('*');
    assert_eq!(session.borrow().app.mode(), Mode::Normal);
    assert_eq!(session.borrow().app.search_query(), "あいう");
    assert_eq!(clipboard.borrow().writes, ["あい", "あいう\n"]);
    assert_eq!(session.borrow().app.notice(), None);
    Ok(())
}

#[test]
fn source_linewise_y_copies_only_the_empty_lines_original_newline() {
    use crate::app::Motion;

    for newline in ["\n", "\r\n"] {
        let source = format!("A{newline}{newline}B");
        let doc = document_from_markdown(Path::new("copy.md"), source);
        let mut session = Session::new(doc);
        let clipboard = Rc::new(RefCell::new(Clipboard::default()));
        session.clipboard = Box::new(clipboard.clone());
        session.toggle_markdown_view().unwrap();
        let layout = session.markdown_layout(None, 40, ImageMode::Text).unwrap();
        session.app.reflow(&layout, 3);
        for action in [
            Action::Move(Motion::LineDown),
            Action::StartVisualLine,
            Action::CopyVisual,
        ] {
            session.apply(action, &layout, layout.body_search_text());
        }
        assert_eq!(clipboard.borrow().writes.len(), 1);
        assert_eq!(clipboard.borrow().writes[0].as_bytes(), newline.as_bytes());
        assert_eq!(session.app.mode(), Mode::Normal);
        assert!(session.app.visual_source().is_none());
        let start = 1 + newline.len();
        assert_eq!(
            session.app.cursor_source(),
            Some(SourceSpan { start, end: start })
        );
    }
}

#[test]
fn selecting_from_a_header_cell_to_the_last_row_copies_the_whole_table() {
    use crate::app::Motion;

    let source = "|名前|備考|個数|\n|---|---|---|\n|りんご||2|\n|みかん|箱入|5|";
    let mut session = Session::new(Document::new(
        "table.md".into(),
        source.into(),
        "table.md".into(),
        vec![],
    ));
    let clipboard = Rc::new(RefCell::new(Clipboard::default()));
    session.clipboard = Box::new(clipboard.clone());
    let display = session.display();
    let layout = Layout::at_width(&display.document, 16);
    session.app.reflow(&layout, 3);
    for action in [
        Action::Move(Motion::CharacterRight),
        Action::Move(Motion::CharacterRight),
        Action::StartVisualLine,
        Action::Move(Motion::LineDown),
        Action::Move(Motion::LineDown),
        Action::CopyVisual,
    ] {
        session.apply(action, &layout, display.document.search_text());
    }
    assert_eq!(
        clipboard.borrow().writes,
        ["名前\t備考\t個数\nりんご\t\t2\nみかん\t箱入\t5"]
    );
    assert_eq!(session.app.mode(), Mode::Normal);
}

#[test]
fn hidden_selection_leaves_clipboard_and_selection_untouched() {
    let source = "```mermaid\nflowchart TD\n A --> B\n```\n";
    let document = Document::new(
        "diagram.md".into(),
        source.into(),
        "diagram.md".into(),
        vec![],
    );
    let mut session = Session::new(document);
    let clipboard = Rc::new(RefCell::new(Clipboard::default()));
    session.clipboard = Box::new(clipboard.clone());
    let resources = TuiMarkdown.resources(source);
    let code = TuiMarkdown.render_with_diagrams(source, 40, &resources, &[(0, None)]);
    let layout = Layout::at_width(&code, 40);
    session.app.reflow(&layout, 10);
    session
        .app
        .place_line_cursor(layout.cursor_for_source_line(1));
    session.apply(Action::StartVisualLine, &layout, code.search_text());
    let selection = session.app.visual_source();
    assert!(selection.is_some());

    let diagram = TuiMarkdown.render_with_diagrams(source, 40, &resources, &[(0, Some(0))]);
    let layout = Layout::at_width(&diagram, 40);
    session.app.reflow(&layout, 10);
    session.apply(
        Action::SearchAtCursor(crate::app::Direction::Backward),
        &layout,
        diagram.search_text(),
    );
    assert_eq!(session.app.mode(), Mode::Visual);
    assert_eq!(session.app.visual_source(), selection);
    assert!(session.app.search_query().is_empty());
    session.apply(Action::CopyVisual, &layout, diagram.search_text());
    assert!(clipboard.borrow().writes.is_empty());
    assert_eq!(session.app.mode(), Mode::Visual);
    assert_eq!(session.app.visual_source(), selection);
    assert_eq!(session.app.notice(), Some("コピーできる本文がありません"));
}
