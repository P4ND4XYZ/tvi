use super::*;

const QUIT_NOTICE: &str = "Unsaved changes. Use :w to save or :q! to quit without saving.";
const LEAVE_NOTICE: &str =
    "Cannot leave this file: unsaved changes. Use :w to save or :e! to discard them.";
const RELOAD_PROMPT: &str = "File changed on disk. Reload and discard your unsaved changes?";
const WRITE_PROMPT: &str = "File changed on disk. Overwrite it with your changes?";

fn open(text: &str) -> (tempfile::TempDir, PathBuf, EditorHarness) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.md");
    fs::write(&path, text).unwrap();
    let harness = EditorHarness::with_document(read_document(&path).unwrap(), 82, 12, None);
    (dir, path, harness)
}

fn command(h: &mut EditorHarness, input: &str) {
    h.type_chars(&format!(":{input}"));
    h.press([Enter]);
    assert_eq!(h.mode(), Mode::Normal);
}

fn edit(h: &mut EditorHarness) {
    h.press([Char('i'), Char('é'), Esc]);
}

fn prompt(h: &EditorHarness) -> Option<&'static str> {
    h.session
        .borrow()
        .edit_files
        .prompt()
        .map(|prompt| prompt.question)
}

fn notify_change(h: &EditorHarness, reload: &mut watch::Reload) -> bool {
    let mut state = h.session.borrow_mut();
    let now = Instant::now();
    reload.queue_change_for_test(state.app.display_epoch(), now);
    reload.poll(&mut state, now, false)
}

// Drive the same replay/buffered/wait boundary as run_document.
fn input_step(
    h: &mut EditorHarness,
    drawn: bool,
    terminal: &mut VecDeque<Event>,
    incoming: Option<Event>,
) -> bool {
    read_input_step(h, drawn, |request| {
        match request {
            InputRead::Buffered => terminal.pop_front(),
            InputRead::Wait(_) => terminal.pop_front().or_else(|| incoming.clone()),
        }
        .map_or(BufferedInput::Empty, BufferedInput::Event)
    })
}

fn read_input_step(
    h: &mut EditorHarness,
    drawn: bool,
    mut read: impl FnMut(InputRead) -> BufferedInput,
) -> bool {
    let mut keys = std::mem::take(&mut h.keys);
    let matched = h.with_layout(|layout| {
        let (event, fresh) = keys
            .next_event(&h.session, drawn, Duration::ZERO, |request| {
                Ok(read(request))
            })
            .unwrap();
        keys.dispatch_event(
            event,
            fresh,
            &h.session,
            &h.runtime,
            layout,
            layout.body_search_text(),
        )
    });
    h.keys = keys;
    matched
}

fn key(ch: char) -> Event {
    Event::Key(KeyEvent::new(Char(ch), KeyModifiers::NONE))
}

#[test]
fn normal_line_deletion_changes_the_file_only_after_save() {
    let original = "**abc**\r\n\r\nkeep";
    let (_dir, path, mut h) = open(original);
    h.press([Right, Char('D')]);
    assert_eq!(h.source(), "**a\r\n\r\nkeep");
    assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
    command(&mut h, "w");
    assert_eq!(fs::read(&path).unwrap(), b"**a\r\n\r\nkeep");
    assert!(!h.session.borrow().app.markdown_dirty());
}

#[test]
fn pending_line_deletion_does_not_carry_over_to_reloaded_source() {
    let (_dir, path, mut h) = open("old\n");
    h.send(Char('d'));
    fs::write(&path, "new\n").unwrap();
    assert!(notify_change(&h, &mut watch::Reload::default()));
    h.draw();
    h.send(Char('d'));
    assert_eq!(h.source(), "new\n");
    assert!(!h.session.borrow().app.markdown_dirty());
    h.press([Char('d')]);
    assert_eq!(h.source(), "");
}

#[cfg(windows)]
#[test]
fn queued_vt_text_and_paste_stay_in_insert_instead_of_confirming_reload() {
    let (_dir, path, mut h) = open("original");
    h.press([Char('i'), Char('x')]);
    fs::write(&path, "external").unwrap();
    let mut reload = watch::Reload::default();
    assert!(notify_change(&h, &mut reload));

    h.keys
        .replay
        .push_back(KeyEvent::new(Char('a'), KeyModifiers::NONE));
    let mut terminal = terminal::queued_vt_events(&["l\x1b[20", "0~l\r\n", "o\x1b[201~b"]);
    assert!(input_step(&mut h, false, &mut terminal, None));
    h.draw();
    for _ in 0..3 {
        assert!(input_step(&mut h, true, &mut terminal, None));
    }
    assert!(terminal.is_empty());
    assert_eq!(h.source(), "xall\noboriginal");
    assert_eq!(h.mode(), Mode::Insert);
    assert_eq!(prompt(&h), Some(RELOAD_PROMPT));
    assert!(!input_step(
        &mut h,
        true,
        &mut terminal,
        Some(Event::Key(KeyEvent::new_with_kind(
            Char('l'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )))
    ));
    assert_eq!(h.source(), "xall\noboriginal");
    assert!(input_step(
        &mut h,
        true,
        &mut terminal,
        Some(Event::Paste("l".into()))
    ));
    assert_eq!(h.source(), "xall\nobloriginal");
    assert!(input_step(&mut h, true, &mut terminal, Some(key('l'))));
    assert_eq!(h.source(), "external");
    assert_eq!(h.mode(), Mode::Normal);
}

#[cfg(windows)]
#[test]
fn partial_vt_paste_does_not_arm_a_reload_or_expire_into_l() {
    let (_dir, path, mut h) = open("original");
    h.press([Char('i'), Char('x')]);
    fs::write(&path, "external").unwrap();
    let mut reload = watch::Reload::default();
    assert!(notify_change(&h, &mut reload));

    let mut tty = terminal::VtTestInput::default();
    let start = Instant::now();
    let late = start + Duration::from_secs(1);
    tty.feed(start, "\x1b[20");
    h.draw();
    assert!(!read_input_step(&mut h, true, |read| tty.read(late, read)));
    assert!(!h.session.borrow().edit_files.ready());

    tty.feed(late, "0~l\r\n");
    h.draw();
    assert!(!read_input_step(&mut h, true, |read| tty.read(late, read)));
    assert_eq!(h.source(), "xoriginal");
    assert!(!h.session.borrow().edit_files.ready());
    tty.feed(late, "o\x1b[201~");
    assert!(read_input_step(&mut h, true, |read| tty.read(late, read)));
    assert_eq!(h.source(), "xl\nooriginal");
    assert!(!h.session.borrow().edit_files.ready());
    assert!(!read_input_step(&mut h, true, |read| tty.read(late, read)));
    assert!(h.session.borrow().edit_files.ready());
    tty.feed(late, "l");
    assert!(read_input_step(&mut h, true, |read| tty.read(late, read)));
    assert_eq!(h.source(), "external");
}

#[cfg(windows)]
#[test]
fn partial_vt_paste_cannot_overwrite_even_when_the_question_is_already_armed() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    command(&mut h, "w");

    let mut tty = terminal::VtTestInput::default();
    let start = Instant::now();
    let later = start + Duration::from_secs(1);
    assert!(!read_input_step(&mut h, true, |read| tty.read(start, read)));
    assert!(h.session.borrow().edit_files.ready());
    tty.feed(start, "\x1b[20");
    assert!(!read_input_step(&mut h, true, |read| tty.read(later, read)));
    tty.feed(later, "0~o\x1b[201~");
    assert!(!read_input_step(&mut h, true, |read| tty.read(later, read)));
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));

    // After Esc has safely cancelled, a late paste tail is still not a command.
    tty.feed(later, "\x1b");
    let latest = later + Duration::from_secs(1);
    assert!(read_input_step(&mut h, true, |read| tty.read(latest, read)));
    assert_eq!(prompt(&h), None);
    tty.feed(latest, "[200~:q!\r\x1b[201~");
    assert!(!read_input_step(&mut h, false, |read| tty.read(latest, read)));
    assert!(!h.session.borrow().app.should_quit());
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    assert_eq!(h.source(), "éoriginal");
}

#[test]
fn bracketed_paste_is_inert_text_in_search_and_command_prompts() {
    let (_dir, path, mut h) = open("needle é");
    for (trigger, text, expected) in [('/', "needle\r\n é", "needle é"), (':', "q!\r\n", "q!")] {
        h.press([Char(trigger)]);
        let mode = h.mode();
        #[cfg(windows)]
        let mut events = terminal::queued_vt_events(&["\x1b[200~", text, "\x1b[201~"]);
        #[cfg(not(windows))]
        let mut events = VecDeque::from([Event::Paste(text.into())]);
        assert!(input_step(&mut h, false, &mut events, None));
        assert_eq!(h.mode(), mode);
        assert_eq!(h.session.borrow().app.prompt(), expected);
        assert!(!h.session.borrow().app.should_quit());
        assert_eq!(fs::read_to_string(&path).unwrap(), "needle é");
        h.press([Esc]);
    }
}

#[test]
fn stale_confirmation_cannot_read_or_write_another_document() {
    for overwrite in [false, true] {
        let (dir, path, mut h) = open("original");
        let other = dir.path().join("other.md");
        fs::write(&other, "other on disk").unwrap();
        edit(&mut h);
        fs::write(&path, "external").unwrap();
        if overwrite {
            command(&mut h, "w");
        } else {
            assert!(notify_change(&h, &mut watch::Reload::default()));
        }
        assert!(!input_step(&mut h, true, &mut VecDeque::new(), None));
        assert!(h.session.borrow().edit_files.ready());

        // Simulate invalidation at a lower layer, bypassing the departure guard.
        let mut state = h.session.borrow_mut();
        state
            .app
            .replace_document(document_from_markdown(&other, "other in memory".into()));
        assert!(state.shown_confirmation().is_none());
        let approval = KeyEvent::new(Char(if overwrite { 'o' } else { 'l' }), KeyModifiers::NONE);
        assert!(state.handle_file_confirmation(approval));
        assert!(!state.edit_files.modal());
        assert_eq!(
            state.app.document().markdown().unwrap().text(),
            "other in memory"
        );
        assert_eq!(fs::read_to_string(path).unwrap(), "external");
        assert_eq!(fs::read_to_string(other).unwrap(), "other on disk");
    }
}

#[test]
fn queued_undo_does_not_leave_a_reload_decision_for_a_clean_buffer() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    assert!(notify_change(&h, &mut watch::Reload::default()));
    assert!(input_step(
        &mut h,
        true,
        &mut VecDeque::from([key('u')]),
        None
    ));
    assert_eq!(h.source(), "original");
    assert!(!h.session.borrow().app.markdown_dirty());
    assert!(h.session.borrow().shown_confirmation().is_none());
    // An old key, even if delivered after the undo, cannot discard or load.
    input_step(&mut h, true, &mut VecDeque::new(), Some(key('l')));
    assert!(!h.session.borrow().edit_files.ready());
    assert_eq!(h.source(), "original");
    assert_eq!(fs::read_to_string(path).unwrap(), "external");
}

#[test]
fn overwrite_ignores_buffered_press_and_app_replay_then_allows_fresh_o() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    command(&mut h, "w");
    let mut terminal =
        VecDeque::from([key('o'), Event::Key(KeyEvent::new(Esc, KeyModifiers::NONE))]);
    h.keys.resize_paste = Some("o".into());
    assert!(!input_step(&mut h, true, &mut terminal, None));
    assert!(input_step(&mut h, true, &mut terminal, None));
    assert_eq!(h.mode(), Mode::Insert);
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    assert!(input_step(&mut h, false, &mut terminal, None));
    assert_eq!(h.mode(), Mode::Normal);
    h.draw();
    assert!(!input_step(
        &mut h,
        true,
        &mut terminal,
        Some(Event::Paste("o".into()))
    ));
    assert!(!input_step(
        &mut h,
        true,
        &mut terminal,
        Some(Event::Key(KeyEvent::new_with_kind(
            Char('o'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )))
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    let edited = h.source();
    assert!(input_step(&mut h, true, &mut terminal, Some(key('o'))));
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
}

#[test]
fn wrapped_confirmation_at_63_shows_question_and_both_choices() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    let mut reload = watch::Reload::default();
    assert!(notify_change(&h, &mut reload));
    h.terminal.backend_mut().resize(63, 8);
    h.draw();
    let rows = (0..8).map(|row| h.row(row)).collect::<Vec<_>>();
    for expected in [
        "File changed on disk.",
        "changes?",
        "[k] Keep editing",
        "[l] Load from disk",
    ] {
        assert!(
            rows.iter().any(|row| row.contains(expected)),
            "{expected}: {rows:?}"
        );
    }
    h.terminal.backend_mut().resize(23, 2);
    h.draw();
    assert!((0..2).any(|row| h.row(row).contains("Discard unsaved edits?")));
    assert!((0..2).any(|row| h.row(row).contains("k/Enter/Esc:Keep l:Load")));
    assert!(!ui::confirmation_fits(
        ratatui::layout::Rect::new(0, 0, 5, 1),
        h.session.borrow().shown_confirmation().unwrap(),
    ));
}

#[test]
fn write_is_verbatim_and_keeps_undo_and_identity_across_its_notification() {
    for original in [
        "alpha\nbeta",
        "alpha\nbeta\n",
        "alpha\r\nbeta",
        "alpha\r\nbeta\r\n",
    ] {
        let (_dir, path, mut h) = open(original);
        let (id, epoch) = {
            let state = h.session.borrow();
            (state.app.document_id(), state.app.display_epoch())
        };
        edit(&mut h);
        command(&mut h, "w");
        assert_eq!(fs::read(path).unwrap(), format!("é{original}").as_bytes());
        let mut reload = watch::Reload::default();
        assert!(!notify_change(&h, &mut reload));
        let state = h.session.borrow();
        assert!(!state.app.markdown_dirty());
        assert_eq!(
            (state.app.document_id(), state.app.display_epoch()),
            (id, epoch)
        );
        drop(state);
        h.press([Char('u')]);
        assert_eq!(h.source(), original);
        assert!(h.session.borrow().app.markdown_dirty());
    }
}

#[test]
fn dirty_quit_aliases_return_to_normal_but_force_quit_never_writes() {
    for alias in ["q", "quit"] {
        let (_dir, path, mut h) = open("original");
        edit(&mut h);
        command(&mut h, alias);
        assert_eq!(h.session.borrow().app.notice(), Some(QUIT_NOTICE));
        assert!(!h.session.borrow().app.should_quit());
        assert_eq!(h.source(), "éoriginal");
        command(&mut h, "q!");
        assert!(h.session.borrow().app.should_quit());
        assert_eq!(fs::read_to_string(path).unwrap(), "original");
    }
    let (_dir, _path, mut h) = open("clean");
    command(&mut h, "q");
    assert!(h.session.borrow().app.should_quit());
}

#[test]
fn explicit_reload_of_identical_contents_still_resets_history() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "éoriginal").unwrap();
    let epoch = h.session.borrow().app.display_epoch();
    command(&mut h, "e!");
    assert_eq!(h.session.borrow().app.display_epoch(), epoch);
    assert_eq!(h.session.borrow().app.document_path(), path);
    assert!(!h.session.borrow().app.markdown_dirty());
    h.press([Char('u')]);
    assert_eq!(h.source(), "éoriginal");
    fs::write(&path, "new\r\n").unwrap();
    command(&mut h, "e!");
    assert_eq!(h.source(), "new\r\n");
}

#[test]
fn dirty_history_and_lua_navigation_including_floats_cannot_depart() {
    let (dir, path, _) = open("origin");
    let next = dir.path().join("next.md");
    fs::write(&next, "[needle](file.md)").unwrap();
    let init = dir.path().join("init.lua");
    fs::write(
        &init,
        format!(
            r#"
        local view = tvi.ui.current_view()
        local initial = view:document():path()
        local next = [=[{}]=]
        local function blocked(path)
            local result = table.pack(view:open_file(path))
            assert(result.n == 2 and result[1] == false)
            local err = result[2]
            assert(err == [=[{LEAVE_NOTICE}]=], tostring(err))
        end
        tvi.keymap.set("normal", "<F3>", function() assert(view:open_file(next)) end)
        tvi.keymap.set("normal", "<F4>", function()
            local doc = view:document()
            blocked(assert(doc:resolve_link(doc:links()[1].id)))
            local ok, err = doc:open_vcs_diff()
            assert(not ok and err:find("Use :w to save first.", 1, true))
            doc:close_vcs_diff()
        end)
        tvi.keymap.set("normal", "<F5>", function()
            view:open_float({{ lines = {{ "Lua chooser" }}, on_key = function()
                blocked(initial)
            end }})
        end)
    "#,
            next.display()
        ),
    )
    .unwrap();
    let mut h = EditorHarness::with_document(read_document(&path).unwrap(), 82, 12, Some(init));
    h.press([KeyCode::F(3)]);
    h.type_chars("/needle");
    h.press([Enter, Char('A'), Char('!'), Esc]);
    let state = |h: &EditorHarness| {
        let state = h.session.borrow();
        (
            state.app.document_id(),
            state.app.display_epoch(),
            state.app.top_row(),
            state.app.cursor_source(),
            state.app.search_query().to_owned(),
            state.app.search_selection(),
        )
    };
    let before = state(&h);
    h.press([KeyCode::F(4)]);
    assert_eq!(h.session.borrow().app.notice(), Some(LEAVE_NOTICE));
    h.press([KeyCode::F(5), Enter]);
    assert!(h.session.borrow().floats.active().is_some());
    h.press([Esc]);
    assert!(h.send_event(KeyEvent::new(Char('o'), KeyModifiers::CONTROL)));
    assert_eq!(h.session.borrow().app.notice(), Some(LEAVE_NOTICE));
    assert_eq!(state(&h), before);
    assert!(h.session.borrow().vcs_diff.can_navigate());
    command(&mut h, "e!");
    assert_eq!(h.session.borrow().app.document_path(), next);
    assert!(h.send_event(KeyEvent::new(Char('o'), KeyModifiers::CONTROL)));
    assert_eq!(h.session.borrow().app.document_path(), path);
}

#[test]
fn native_monitor_confirmation_during_insert_keeps_the_triggering_edit_and_mode() {
    let (_dir, path, mut h) = open("original");
    let mut reload = watch::Reload::default();
    assert!(!reload.poll(&mut h.session.borrow_mut(), Instant::now(), false));
    h.press([Char('i')]);
    fs::write(&path, "external").unwrap();
    h.press([Char('x')]);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !reload.poll(&mut h.session.borrow_mut(), Instant::now(), false) {
        assert!(
            Instant::now() < deadline,
            "no notification from native watcher"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    h.draw();
    assert!((0..12).any(|row| h.row(row).contains(RELOAD_PROMPT)));
    assert!((0..12).any(|row| h.row(row).contains("[k] Keep editing")));
    assert_eq!(h.source(), "xoriginal");
    assert_eq!(h.mode(), Mode::Insert);
    h.press([Enter]);
    assert_eq!(h.mode(), Mode::Insert);
    assert!(!notify_change(&h, &mut reload));
    h.press([Char('y'), Esc]);
    assert_eq!(h.source(), "xyoriginal");
    command(&mut h, "w");
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    h.press([Char('c')]);
    assert_eq!(fs::read_to_string(path).unwrap(), "external");
    assert!(h.session.borrow().app.markdown_dirty());
}

#[test]
fn load_reads_fresh_utf8_and_failed_load_leaves_insert_and_undo_intact() {
    let (_dir, path, mut h) = open("original");
    h.press([Char('i'), Char('x')]);
    let mut reload = watch::Reload::default();
    fs::write(&path, "external").unwrap();
    assert!(notify_change(&h, &mut reload));
    fs::write(&path, [0xff]).unwrap();
    h.press([Char('l')]);
    assert_eq!(h.source(), "xoriginal");
    assert_eq!(h.mode(), Mode::Insert);
    assert!(
        h.session
            .borrow()
            .app
            .notice()
            .unwrap()
            .starts_with("Cannot reload file:")
    );
    assert!(notify_change(&h, &mut reload));
    fs::write(&path, "fresh\r\n").unwrap();
    h.press([Char('l')]);
    assert_eq!(h.source(), "fresh\r\n");
    assert_eq!(h.mode(), Mode::Normal);
    assert!(!h.session.borrow().app.markdown_dirty());
    h.press([Char('u')]);
    assert_eq!(h.source(), "fresh\r\n");
}

#[test]
fn save_detects_late_changes_and_requires_explicit_approval_of_the_latest_version() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "first").unwrap();
    command(&mut h, "w"); // No watcher ever polled.
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    assert!(!h.send_event(KeyEvent::new(Char('o'), KeyModifiers::CONTROL)));
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    h.press([Enter]);
    assert_eq!(fs::read_to_string(&path).unwrap(), "first");
    command(&mut h, "w");
    fs::write(&path, "second").unwrap();
    h.press([Char('o')]);
    assert_eq!(prompt(&h), None);
    assert_eq!(
        h.session.borrow().app.notice(),
        Some("File changed again. Use :w to review the new version.")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    assert!(h.session.borrow().app.markdown_dirty());
    h.send(Char('o'));
    assert_eq!(fs::read_to_string(&path).unwrap(), "second");
    if h.mode() == Mode::Insert {
        h.press([Esc, Char('u')]); // os repeat may be delivered as ordinary o, never approval
    }
    command(&mut h, "w");
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    h.press([Char('o')]);
    assert_eq!(prompt(&h), None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "éoriginal");
    assert!(!h.session.borrow().app.markdown_dirty());
}

#[test]
fn overwrite_approval_does_not_follow_a_replaced_file_with_the_same_bytes() {
    let (dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    command(&mut h, "w");
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    let replacement = dir.path().join("other.md");
    fs::write(&replacement, "external").unwrap();
    fs::rename(replacement, &path).unwrap();
    h.press([Char('o')]);
    assert_eq!(prompt(&h), None);
    assert_eq!(fs::read_to_string(path).unwrap(), "external");
    assert!(h.session.borrow().app.markdown_dirty());
}

#[test]
fn invalid_deleted_and_readonly_files_are_not_replaced_or_accepted_as_saved() {
    let (_dir, path, mut h) = open("original");
    edit(&mut h);
    fs::write(&path, "changed").unwrap();
    command(&mut h, "w");
    fs::write(&path, [0xff]).unwrap();
    h.press([Char('o')]);
    assert_eq!(fs::read(&path).unwrap(), [0xff]);
    assert!(
        h.session
            .borrow()
            .app
            .notice()
            .unwrap()
            .starts_with("Cannot save file:")
    );
    command(&mut h, "e!");
    assert!(
        h.session
            .borrow()
            .app
            .notice()
            .unwrap()
            .starts_with("Cannot reload file:")
    );

    fs::remove_file(&path).unwrap();
    command(&mut h, "w");
    assert!(!path.exists());
    command(&mut h, "e!");
    assert_eq!(h.source(), "éoriginal");

    fs::write(&path, "original").unwrap();
    let writable = fs::metadata(&path).unwrap().permissions();
    let mut readonly = writable.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    command(&mut h, "w");
    let contents = fs::read_to_string(&path).unwrap();
    fs::set_permissions(&path, writable).unwrap();
    assert_eq!(contents, "original");
    assert!(h.session.borrow().app.markdown_dirty());
    h.press([Char('u')]);
    assert_eq!(h.source(), "original");
    assert!(!h.session.borrow().app.markdown_dirty());
}

#[test]
fn write_will_not_break_hard_links() {
    let (dir, path, mut h) = open("original");
    let second = dir.path().join("hard-link.md");
    fs::hard_link(&path, &second).unwrap();
    edit(&mut h);
    command(&mut h, "w");
    assert!(h.session.borrow().app.markdown_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "original");
    assert_eq!(fs::read_to_string(&second).unwrap(), "original");
    fs::write(&second, "still linked").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "still linked");
}

#[cfg(windows)]
#[test]
fn write_does_not_remove_windows_alternate_data_streams() {
    let (dir, path, mut h) = open("original");
    let stream = dir.path().join("file.md:extra");
    fs::write(&stream, "external metadata").unwrap();
    edit(&mut h);
    command(&mut h, "w");
    assert!(h.session.borrow().app.markdown_dirty());
    assert_eq!(fs::read_to_string(path).unwrap(), "original");
    assert_eq!(fs::read_to_string(stream).unwrap(), "external metadata");
}

#[test]
fn empty_file_is_writable() {
    let (_dir, path, mut h) = open("");
    edit(&mut h);
    command(&mut h, "w");
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "é",
        "{:?}",
        h.session.borrow().app.notice()
    );
    assert!(!h.session.borrow().app.markdown_dirty());
}

#[test]
fn disk_confirmation_owns_float_input_and_host_navigation_until_dismissed() {
    let (dir, path, _) = open("original");
    let next = dir.path().join("next.md");
    fs::write(&next, "target").unwrap();
    let init = dir.path().join("init.lua");
    fs::write(
        &init,
        r#"
        local view = tvi.ui.current_view()
        tvi.keymap.set("normal", "<F3>", function()
            view:open_float({ lines = {"Lua chooser"}, on_key = function()
                tvi.ui.notify("float handled key")
            end })
        end)
    "#,
    )
    .unwrap();
    let mut h = EditorHarness::with_document(read_document(&path).unwrap(), 82, 12, Some(init));
    edit(&mut h);
    h.press([KeyCode::F(3)]);
    let float = h.session.borrow().floats.active();
    assert!(float.is_some());
    fs::write(&path, "external").unwrap();
    let mut reload = watch::Reload::default();
    assert!(notify_change(&h, &mut reload));
    assert!(h.session.open_file(BODY_VIEW, &next).is_err());
    assert!(h.session.scroll_to_line(BODY_VIEW, 3).is_err());
    h.press([Char('k')]);
    assert_eq!(h.session.borrow().floats.active(), float);
    h.press([Enter]);
    assert_eq!(h.session.borrow().app.notice(), Some("float handled key"));
    h.press([Esc]);
    assert_eq!(h.source(), "éoriginal");
}

#[test]
fn unnamed_register_survives_navigation_reload_and_save() {
    let (dir, _, mut h) = open("**copy**");
    let target = dir.path().join("target.md");
    fs::write(&target, "").unwrap();
    assert!(!h.send(Char('y')));
    h.press([Char('y')]);
    h.session.open_file(BODY_VIEW, &target).unwrap();
    h.draw();
    h.press([Char('p')]);
    assert_eq!(h.source(), "**copy**");
    command(&mut h, "w");
    assert_eq!(fs::read(&target).unwrap(), b"**copy**");
    fs::write(&target, "latest\r\nnext").unwrap();
    command(&mut h, "e!");
    h.session.scroll_to_line(BODY_VIEW, 1).unwrap();
    h.draw();
    h.press([Char('p')]);
    command(&mut h, "w");
    assert_eq!(fs::read(&target).unwrap(), b"latest\r\n**copy**\r\nnext");
    h.press([Char('u')]);
    assert_eq!(h.source(), "latest\r\nnext");
    h.press([Char('p')]);
    assert_eq!(h.source(), "latest\r\n**copy**\r\nnext");
}

#[test]
fn register_put_cannot_edit_through_a_pending_write_confirmation() {
    let (_dir, path, mut h) = open("body");
    h.type_chars("vy");
    edit(&mut h);
    fs::write(&path, "external").unwrap();
    command(&mut h, "w");
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    h.send(Char('p'));
    assert_eq!(prompt(&h), Some(WRITE_PROMPT));
    assert_eq!(h.source(), "ébody");
    h.press([Esc, Char('p')]);
    assert_eq!(h.source(), "ébbody");
}

#[test]
fn terminal_paste_and_backspace_do_not_overwrite_the_register() {
    let (_dir, _, mut h) = open("AB");
    h.type_chars("vyi");
    let mut terminal = VecDeque::new();
    assert!(input_step(
        &mut h,
        false,
        &mut terminal,
        Some(Event::Paste("12".into()))
    ));
    h.press([Backspace, Esc, Char('p')]);
    assert_eq!(h.source(), "1AAB");
}
