use super::{super::vcs_diff as jobs, *};
use crate::vcs::ReadError;
use ratatui::{Terminal, backend::TestBackend};
use std::{
    fmt::Write as _,
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Sender},
    },
    thread,
};

struct Work {
    work: jobs::Work,
    cancelled: Arc<AtomicBool>,
    send: Sender<jobs::Computed>,
}

struct FrameWork {
    work: jobs::presentation::Work,
    cancelled: Arc<AtomicBool>,
    send: Sender<jobs::presentation::ResultFrame>,
}

impl FrameWork {
    fn finish(self) {
        let frame = self.work.prepare(&self.cancelled).expect("live frame");
        assert!(self.send.send(frame).is_ok());
    }

    fn finish_after_cancellation(self) {
        assert!(self.cancelled.load(Ordering::Relaxed));
        let frame = self
            .work
            .prepare(&AtomicBool::new(false))
            .expect("late frame");
        assert!(self.send.send(frame).is_ok());
    }
}

impl Work {
    fn complete(self, basis: Result<Option<&str>, ReadError>) {
        let result = self.work.compute(
            |_| basis.map(|text| text.map(str::to_owned)),
            &self.cancelled,
        );
        assert!(self.send.send(result.expect("live comparison")).is_ok());
    }

    fn refresh(self) {
        let result = self
            .work
            .compute(|_| panic!("checkout must be frozen"), &self.cancelled);
        assert!(self.send.send(result.expect("live comparison")).is_ok());
    }

    fn finish_late(self, basis: &str) {
        assert!(self.cancelled.load(Ordering::Relaxed));
        let output = self
            .work
            .compute(|_| Ok(Some(basis.to_owned())), &AtomicBool::new(false));
        assert!(
            self.send
                .send(output.expect("uncancellable work finished"))
                .is_err()
        );
    }
}

struct Harness {
    dir: tempfile::TempDir,
    path: PathBuf,
    session: Rc<RefCell<Session>>,
    runtime: Runtime,
    terminal: Terminal<TestBackend>,
    outstanding: Rc<RefCell<VecDeque<Work>>>,
}

impl Harness {
    fn new(text: &str, lua: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("work.md");
        let init = dir.path().join("init.lua");
        fs::write(&path, text).unwrap();
        fs::write(init.as_path(), lua).unwrap();
        let session = Rc::new(RefCell::new(Session::new(read_document(&path).unwrap())));
        let outstanding = Rc::new(RefCell::new(VecDeque::new()));
        let jobs = outstanding.clone();
        session
            .borrow_mut()
            .vcs_diff
            .set_launcher(Box::new(move |work, cancelled| {
                let (send, receive) = mpsc::channel();
                jobs.borrow_mut().push_back(Work {
                    work,
                    cancelled,
                    send,
                });
                Ok(receive)
            }));
        session.borrow_mut().vcs_diff.draw_inline_for_test();
        let (runtime, error) = Runtime::load_from(session.clone(), Some(init));
        assert_eq!(error, None);
        Self {
            dir,
            path,
            session,
            runtime,
            terminal: Terminal::new(TestBackend::new(65, 16)).unwrap(),
            outstanding,
        }
    }

    fn lua(&self, command: &str) {
        assert!(
            self.runtime
                .run_command(command, DocumentKind::Markdown)
                .unwrap()
        );
    }

    fn patch(&self, text: &str) {
        // Exercise the VCS handoff without timing or an OS watch in most scenarios.
        assert!(
            !self
                .session
                .borrow_mut()
                .accept_watched_markdown(text.to_owned())
        );
    }

    fn work(&self) -> Work {
        self.outstanding
            .borrow_mut()
            .pop_front()
            .expect("scheduled comparison")
    }

    fn poll(&self) -> bool {
        self.session.borrow_mut().advance_vcs_diff(
            jobs::Geometry {
                width: 65,
                mode: ImageMode::Text,
            },
            true,
        )
    }

    fn control_frames(&self) -> Rc<RefCell<VecDeque<FrameWork>>> {
        let pending = Rc::new(RefCell::new(VecDeque::new()));
        let sender = pending.clone();
        self.session
            .borrow_mut()
            .vcs_diff
            .set_presentation_launcher(move |work, cancelled| {
                let (send, receive) = mpsc::channel();
                sender.borrow_mut().push_back(FrameWork {
                    work,
                    cancelled,
                    send,
                });
                Ok(receive)
            });
        pending
    }

    fn handoff(&self, reload: &mut watch::Reload, width: u16) -> bool {
        self.handoff_with_mode(reload, width, ImageMode::Text)
    }

    fn handoff_with_mode(&self, reload: &mut watch::Reload, width: u16, mode: ImageMode) -> bool {
        poll_markdown_handoff(
            &mut self.session.borrow_mut(),
            reload,
            Instant::now(),
            false,
            |_| Ok(Some(jobs::Geometry { width, mode })),
        )
        .unwrap()
        .1
    }

    fn watcher_without_os(&self) -> watch::Reload {
        let mut reload = watch::Reload::default();
        let epoch = self.session.borrow().app.display_epoch();
        reload.queue_change_for_test(epoch, Instant::now());
        reload
    }

    fn dispatch(&self, keys: &mut InputQueue, key: KeyCode) {
        let (frame, display) = {
            let mut state = self.session.borrow_mut();
            (state.vcs_diff.frame().cloned(), state.display())
        };
        let borrowed;
        let layout = if let Some(frame) = &frame {
            &frame.layout
        } else {
            borrowed = markdown_frame_layout(&display, None, 65, ImageMode::Text);
            &borrowed
        };
        assert!(keys.dispatch(
            Some(KeyEvent::new(key, KeyModifiers::NONE)),
            &self.session,
            &self.runtime,
            layout,
            layout.body_search_text(),
        ));
    }

    fn draw(&mut self) -> bool {
        paint(&self.session, &self.runtime, &mut self.terminal);
        deliver_vcs_diff(&self.session, &self.runtime)
    }

    fn assert_body(&self, text: &str) {
        assert_eq!(
            self.session
                .borrow()
                .app
                .document()
                .markdown()
                .unwrap()
                .text(),
            text
        );
    }

    fn snapshot(&self) -> Arc<DiffSnapshot> {
        self.session.borrow().app.comparison().unwrap().clone()
    }

    fn no_comparison(&self) {
        assert!(self.session.borrow().app.comparison().is_none());
    }
}

fn paint(session: &RefCell<Session>, runtime: &Runtime, terminal: &mut Terminal<TestBackend>) {
    terminal
        .draw(|frame| {
            let mut state = session.borrow_mut();
            if let Some(owned) = state.vcs_diff.frame().cloned() {
                state.draw(frame, &owned.layout, runtime);
                return;
            }
            let display = state.display();
            let snapshot = state.app.comparison().cloned();
            let layout = markdown_frame_layout(
                &display,
                snapshot.as_deref(),
                frame.area().width,
                state.image_mode,
            );
            state.draw(frame, &layout, runtime);
        })
        .unwrap();
}

#[test]
fn saving_while_opening_coalesces_and_only_the_newest_result_calls_lua() {
    let old = "# Title\n\n[Old](old.md)\n";
    let latest = "# Title\n\n[Latest](new.md)\n";
    let mut h = Harness::new(
        old,
        r#"
        local doc = tvi.ui.current_view():document()
        local calls, done = 0, false
        local add = tvi.command.add
        add("Open", function()
            for _, opts in ipairs({false, {on_complete = true}}) do
                local started, err = doc:open_vcs_diff(opts)
                assert(started == false and type(err) == "string")
            end
            local started, err = doc:open_vcs_diff({on_complete = function(count, failure)
                calls = calls + 1
                assert(count == 1 and failure == nil)
                assert(doc:type() == "md" and doc:links()[1].label == "Latest")
                assert(doc:next_diff() and not doc:next_diff() and not doc:prev_diff())
                local duplicate, message = doc:open_vcs_diff()
                assert(duplicate == false and message == nil)
                done = true
            end})
            assert(started == true and err == nil)
            started, err = doc:open_vcs_diff({on_complete = function() calls = calls + 100 end})
            assert(started == false and err == nil)
            assert(not doc:next_diff() and not doc:prev_diff())
        end)
        add("Pending", function() assert(calls == 0 and doc:links()[1].label == "Old") end)
        add("Checked", function() assert(calls == 1 and done) end)
    "#,
    );
    assert!(!h.draw());
    assert!(!h.poll());
    assert!(h.outstanding.borrow().is_empty());
    h.lua("Open");
    let initial = h.work();
    h.patch("intermediate");
    h.patch(latest);
    h.patch(latest);
    assert!(!h.poll());
    assert!(h.outstanding.borrow().is_empty());

    initial.complete(Ok(Some(old)));
    assert!(!h.poll());
    h.no_comparison();
    h.assert_body(old);
    h.lua("Pending");
    h.work().refresh();
    assert!(h.poll());
    h.assert_body(latest);
    assert_eq!(h.snapshot().difference.hunks.len(), 1);
    assert!(h.draw());
    h.lua("Checked");
    assert!(!h.poll());
    assert!(!h.draw());
    assert!(h.outstanding.borrow().is_empty());
}

#[test]
fn a_zero_comparison_follows_real_watch_reads_without_moving_the_basis() {
    let mut h = Harness::new(
        "**same**",
        r##"
        local doc = tvi.ui.current_view():document()
        local calls, count, failure = 0
        local add = tvi.command.add
        add("Open", function()
            local ok, err = doc:open_vcs_diff({on_complete = function(n, e)
                calls, count, failure = calls + 1, n, e
            end})
            assert(ok and err == nil)
        end)
        add("Zero", function()
            assert(calls == 1 and count == 0 and failure == nil)
            assert(not doc:next_diff() and not doc:prev_diff())
        end)
        add("Changed", function()
            assert(calls == 1 and doc:next_diff() and not doc:next_diff())
        end)
        add("Close", function()
            assert(select("#", doc:close_vcs_diff()) == 0)
            assert(select("#", doc:close_vcs_diff()) == 0)
            assert(not doc:prev_diff())
        end)
        add("Reopened", function()
            assert(calls == 2 and count == 0 and failure == nil and not doc:next_diff())
        end)
    "##,
    );
    let before = h.session.borrow().app.document_id();
    let epoch = h.session.borrow().app.display_epoch();
    h.lua("Open");
    h.work().complete(Ok(Some("*same*")));
    assert!(h.poll() && h.draw());
    h.lua("Zero");
    let initial = h.snapshot();
    assert_eq!(initial.base.search_text(), "same");
    assert_eq!(h.session.borrow().app.document_id(), before);

    fs::write(&h.path, "different").unwrap();
    let mut reload = watch::Reload::default();
    let now = Instant::now();
    reload.queue_change_for_test(epoch, now);
    assert!(!reload.poll(&mut h.session.borrow_mut(), now, false));
    assert!(!reload.waiting_for_read());
    assert!(!h.poll());
    h.assert_body("**same**");
    assert!(Arc::ptr_eq(&h.snapshot(), &initial));
    h.work().refresh();
    assert!(h.poll());
    h.assert_body("different");
    assert!(Arc::ptr_eq(&h.snapshot().base, &initial.base));
    assert_eq!(h.snapshot().difference.hunks.len(), 1);
    assert_ne!(h.session.borrow().app.document_id(), before);
    assert_eq!(h.session.borrow().app.display_epoch(), epoch);
    assert!(!h.draw());
    h.lua("Changed");
    assert!(!h.draw());

    h.patch("obsolete update");
    assert!(!h.poll());
    let obsolete = h.work();
    h.patch("same");
    let shown = h.snapshot();
    obsolete.refresh();
    assert!(!h.poll());
    assert!(Arc::ptr_eq(&shown, &h.snapshot()));
    h.assert_body("different");
    h.work().refresh();
    assert!(h.poll());
    assert!(!h.draw());
    h.lua("Zero");
    h.assert_body("same");

    h.patch("different");
    assert!(!h.poll());
    h.work().refresh();
    assert!(h.poll());
    h.lua("Close");
    assert!(h.poll());
    h.no_comparison();
    h.assert_body("different");

    h.lua("Open");
    h.work().complete(Ok(Some("different")));
    assert!(h.poll() && h.draw());
    h.lua("Reopened");
    assert_eq!(h.snapshot().base.search_text(), "different");
}

#[test]
fn missing_and_failed_basis_are_not_empty_success_and_failure_can_reopen() {
    let mut h = Harness::new(
        "",
        r#"
        local doc = tvi.ui.current_view():document()
        local add = tvi.command.add
        local outcomes = {}
        local function on_complete(count, err)
            outcomes[#outcomes + 1] = { count = count, err = err }
            if err and err.kind == "base_path_missing" then
                assert(not doc:next_diff() and not doc:prev_diff())
                assert(doc:open_vcs_diff({on_complete = on_complete}))
            end
        end
        add("Open", function() assert(doc:open_vcs_diff({on_complete = on_complete})) end)
        add("Missing", function()
            assert(#outcomes == 1 and outcomes[1].count == nil)
            assert(outcomes[1].err.kind == "base_path_missing")
            assert(outcomes[1].err.message == "File not found in base revision.")
        end)
        add("Failed", function()
            assert(#outcomes == 2 and outcomes[2].count == nil)
            assert(outcomes[2].err.kind == "comparison_failed")
            assert(type(outcomes[2].err.message) == "string" and #outcomes[2].err.message > 0)
        end)
        add("Empty", function()
            assert(#outcomes == 3 and outcomes[3].count == 0 and outcomes[3].err == nil)
        end)
    "#,
    );
    h.lua("Open");
    h.work().complete(Ok(None));
    assert!(h.poll() && h.draw());
    h.no_comparison();
    h.lua("Missing");
    h.work().complete(Err(ReadError::RevisionUnavailable));
    assert!(h.poll() && h.draw());
    h.no_comparison();
    h.lua("Failed");
    h.lua("Open");
    h.work().complete(Ok(Some("")));
    assert!(h.poll() && h.draw());
    h.lua("Empty");
    assert!(h.snapshot().difference.hunks.is_empty());
}

#[test]
fn closing_pending_or_displayed_keeps_latest_right_and_rejects_late_results() {
    let mut h = Harness::new(
        "before",
        r##"
        local doc = tvi.ui.current_view():document()
        local calls = 0
        local add = tvi.command.add
        add("Open", function()
            assert(doc:open_vcs_diff({on_complete = function() calls = calls + 1 end}))
        end)
        add("Close", function()
            assert(select("#", doc:close_vcs_diff()) == 0)
            assert(select("#", doc:close_vcs_diff()) == 0)
            assert(doc:type() == "md")
        end)
        add("NoCalls", function() assert(calls == 0 and not doc:prev_diff()) end)
        add("Once", function() assert(calls == 1 and not doc:next_diff()) end)
    "##,
    );
    h.lua("Open");
    let old = h.work();
    h.patch("saved before first result");
    h.lua("Close");
    assert!(h.poll());
    h.assert_body("saved before first result");
    h.no_comparison();
    h.lua("NoCalls");

    h.lua("Open");
    old.finish_late("wrong basis");
    assert!(!h.poll() && !h.draw());
    let reopened = h.work();
    h.patch("intermediate");
    h.patch("saved before first result");
    reopened.complete(Ok(Some("basis")));
    assert!(!h.poll());
    h.work().refresh();
    assert!(h.poll() && h.draw());
    assert_eq!(h.snapshot().base.search_text(), "basis");
    h.assert_body("saved before first result");

    h.patch("saved while showing both panes");
    assert!(!h.poll());
    let running = h.work();
    h.lua("Close");
    running.finish_late("unused");
    assert!(h.poll() && !h.draw());
    h.no_comparison();
    h.assert_body("saved while showing both panes");
    h.lua("Once");
}

#[test]
fn switching_and_history_cannot_retarget_a_stale_handle_or_deliver_its_callback() {
    let mut h = Harness::new(
        "only first",
        r#"
        local view = tvi.ui.current_view()
        local old, current = view:document(), nil
        local calls = 0
        local add = tvi.command.add
        add("Open", function()
            assert(old:open_vcs_diff({on_complete = function() calls = calls + 100 end}))
        end)
        add("Switch", function()
            local path = assert(old:path()):gsub("work%.md$", "other.md")
            assert(view:open_file(path))
            current = view:document()
            assert(current:open_vcs_diff({on_complete = function(n, err)
                assert(n == 1 and err == nil)
                calls = calls + 1
            end}))
            for _, method in ipairs({"next_diff", "prev_diff", "close_vcs_diff"}) do
                assert(not pcall(function() old[method](old) end))
            end
            local ok, err = old:open_vcs_diff()
            assert(ok == false and err)
        end)
        add("Returned", function()
            assert(calls == 1)
            assert(not pcall(function() return old:next_diff() end))
            assert(not pcall(function() return current:prev_diff() end))
            assert(not view:document():next_diff())
        end)
    "#,
    );
    fs::write(h.dir.path().join("other.md"), "right second").unwrap();
    h.lua("Open");
    let a = h.work();
    h.lua("Switch");
    h.work().complete(Ok(Some("left second")));
    assert!(h.poll() && h.draw());
    let second = h.snapshot();
    a.finish_late("late first");
    assert!(!h.poll() && !h.draw());
    assert!(Arc::ptr_eq(&second, &h.snapshot()));
    h.assert_body("right second");
    h.session.borrow_mut().apply(Action::JumpBack, &[], "");
    assert!(!h.poll() && !h.draw());
    h.no_comparison();
    h.assert_body("only first");
    h.lua("Returned");
}

#[test]
fn completion_can_navigate_from_the_logical_position_and_reenter_close_and_open() {
    let right = "# First\n\nnew first\n\n# Shared\n\nnew last\n";
    let latest = "# First\n\nnew first\n\n# Shared\n\nsaved last\n";
    let base = "# First\n\nold first\n\n# Shared\n\nold last\n";
    let mut h = Harness::new(
        right,
        r#"
        local doc = tvi.ui.current_view():document()
        local add = tvi.command.add
        local calls, selected = 0, false
        add("Position", function() doc:scroll_to_line(7) end)
        add("Open", function()
            assert(doc:open_vcs_diff({on_complete = function(n, err)
                assert(n == 2 and err == nil)
                assert(doc:prev_diff())
                assert(not doc:next_diff()) -- logically at the last hunk, although the top is zero
                assert(doc:prev_diff() and not doc:prev_diff())
                selected = true
                doc:close_vcs_diff()
                assert(not doc:next_diff())
                assert(doc:open_vcs_diff({on_complete = function(next_n, next_err)
                    assert(next_n == 0 and next_err == nil)
                    calls = calls + 1
                end}))
            end}))
        end)
        add("Checked", function() assert(selected and calls == 1) end)
    "#,
    );
    h.lua("Position");
    assert!(!h.draw());
    assert_eq!(h.session.borrow().app.top_row(), 0);
    h.lua("Open");
    let opening = h.work();
    h.patch(latest);
    opening.complete(Ok(Some(base)));
    assert!(!h.poll());
    h.work().refresh();
    assert!(h.poll() && h.draw());
    h.assert_body(latest);
    h.work().complete(Ok(Some(latest)));
    // As in the UI loop, draw the earlier callback's accepted jump before
    // trying to publish the view opened by that same callback.
    assert!(!h.draw());
    assert!(h.poll() && h.draw());
    h.lua("Checked");
}

#[test]
fn lua_navigation_selects_a_deletion_only_hunk_but_not_its_padding() {
    let right = "# Head\n\nunchanged before\n\n# Tail\n\nunchanged after\n";
    let base = "# Head\n\nunchanged before\n\n> removed quote\n\n# Tail\n\nunchanged after\n";
    let mut h = Harness::new(
        right,
        r#"
        local doc = tvi.ui.current_view():document()
        local add = tvi.command.add
        add("Open", function() assert(doc:open_vcs_diff()) end)
        add("Select", function()
            assert(doc:next_diff() and not doc:next_diff() and not doc:prev_diff())
        end)
    "#,
    );
    h.lua("Open");
    h.work().complete(Ok(Some(base)));
    assert!(h.poll());
    assert!(!h.draw());
    h.lua("Select");
    assert!(!h.draw());
    assert!(h.session.borrow().app.cursor_source().is_none());
    h.assert_body(right);
}

#[test]
fn closing_after_a_save_restores_the_normal_view_position_and_search() {
    let mut base = String::new();
    for i in 0..30 {
        writeln!(base, "# Section {i}\n\nText {i}\n").unwrap();
    }
    let text = base.replace("Text 28", "New text 28");
    let mut h = Harness::new(
        &text,
        r#"
        local doc = tvi.ui.current_view():document()
        local add = tvi.command.add
        add("Open", function() assert(doc:open_vcs_diff()) end)
        add("Next", function() assert(doc:next_diff()) end)
        add("Close", function() doc:close_vcs_diff() end)
    "#,
    );
    {
        let mut s = h.session.borrow_mut();
        let md = s.display();
        let layout = Layout::at_width(&md.document, 65);
        let search_text = md.document.search_text();
        s.app.reflow(&layout, 15);
        s.apply(
            Action::StartSearch(Direction::Forward),
            &layout,
            search_text,
        );
        for ch in "Text 5".chars() {
            s.apply(Action::Insert(ch), &layout, search_text);
        }
        s.apply(Action::Submit, &layout, search_text);
    }
    assert!(!h.draw());
    let ordinary = h.session.borrow().app.top_row();
    assert!(ordinary > 0);
    h.lua("Open");
    h.work().complete(Ok(Some(&base)));
    assert!(h.poll());
    assert!(!h.draw());
    h.lua("Next");
    assert!(!h.draw());
    assert!(h.session.borrow().app.top_row() > ordinary);
    let latest = text.replace("New text 28", "Latest text 28");
    h.patch(&latest);
    h.lua("Close");
    assert!(h.poll());
    assert!(!h.draw());
    h.assert_body(&latest);
    let state = h.session.borrow();
    assert_eq!(state.app.top_row(), ordinary);
    assert_eq!(state.app.search_query(), "Text 5");
    assert!(state.app.search_selection().is_some());
    assert!(state.app.comparison().is_none());
}

#[test]
fn input_uses_the_old_frame_until_latest_right_and_geometry_are_ready() {
    let base = "A paragraph in the old frame.\n\n".repeat(200);
    let saved = format!("{base}Latest right.\n");
    let mut h = Harness::new(&base, "");
    assert!(!h.draw());
    let frames = h.control_frames();
    let mut reload = h.watcher_without_os();
    let mut keys = InputQueue::default();
    assert_eq!(h.session.borrow_mut().open_vcs_diff(Ok(None)), Ok(true));
    h.work().complete(Ok(Some(&base)));
    assert!(!h.handoff(&mut reload, 65));
    let old_geometry_and_right = frames.borrow_mut().pop_front().unwrap();

    h.dispatch(&mut keys, KeyCode::Char('G'));
    assert!(h.session.borrow().app.top_row() > 0);
    h.no_comparison();
    h.assert_body(&base);
    fs::write(&h.path, &saved).unwrap();
    reload.queue_change_for_test(h.session.borrow().app.display_epoch(), Instant::now());
    assert!(!h.handoff(&mut reload, 71));
    h.work().refresh();
    old_geometry_and_right.finish_after_cancellation();
    assert!(!h.handoff(&mut reload, 71));
    let old_geometry = frames.borrow_mut().pop_front().unwrap();
    old_geometry.finish();
    assert!(!h.handoff(&mut reload, 83));
    let latest_geometry = frames.borrow_mut().pop_front().unwrap();
    h.no_comparison();
    h.dispatch(&mut keys, KeyCode::Char('j'));
    h.assert_body(&base);
    latest_geometry.finish();
    assert!(h.handoff(&mut reload, 83));
    h.assert_body(&saved);
    assert_eq!(h.snapshot().difference.hunks.len(), 1);
    let state = h.session.borrow();
    let frame = state.vcs_diff.frame().unwrap();
    assert_eq!(frame.geometry.width, 83);
    assert!(frame.layout.body_search_text().contains("Latest right."));
}

#[test]
fn key_selected_hunk_is_drawn_before_a_ready_save_and_remains_selected() {
    let content = (0..32).fold(String::new(), |mut s, n| {
        writeln!(s, "Part {n}\n").unwrap();
        s
    });
    let before = format!("{content}old hunk\n\nTail\n");
    let work = format!("{content}new hunk\n\nTail\n");
    let saved = format!("{content}new hunk\n\n**Tail**\n");
    let mut h = Harness::new(
        &work,
        r#"
        local doc = tvi.ui.current_view():document()
        local calls = 0
        tvi.keymap.set("normal", "<F2>", function()
            if doc:next_diff() then calls = calls + 1 end
        end)
        tvi.command.add("Checked", function()
            assert(calls == 1 and not doc:next_diff() and not doc:prev_diff())
        end)
    "#,
    );
    assert!(!h.draw());
    let mut reload = h.watcher_without_os();
    assert_eq!(h.session.borrow_mut().open_vcs_diff(Ok(None)), Ok(true));
    h.work().complete(Ok(Some(&before)));
    assert!(h.handoff(&mut reload, 65));
    assert!(!h.draw());

    let frames = h.control_frames();
    fs::write(&h.path, &saved).unwrap();
    reload.queue_change_for_test(h.session.borrow().app.display_epoch(), Instant::now());
    assert!(!h.handoff(&mut reload, 65));
    h.work().refresh();
    assert!(!h.handoff(&mut reload, 65));
    frames.borrow_mut().pop_front().unwrap().finish();

    let mut keys = InputQueue::default();
    let top = h.session.borrow().app.top_row();
    h.dispatch(&mut keys, KeyCode::F(2));
    assert!(!h.handoff(&mut reload, 65));
    h.assert_body(&work);
    assert!(!h.draw());
    assert!(h.session.borrow().app.top_row() > top);
    assert!(h.handoff(&mut reload, 65));
    h.assert_body(&saved);
    assert!(!h.draw());
    h.lua("Checked");
}

#[test]
fn initial_success_and_missing_basis_can_each_close_the_requesting_float() {
    for basis in [Some("left"), None] {
        let mut h = Harness::new(
            "right",
            r#"
            local view = tvi.ui.current_view()
            local doc = view:document()
            local result, calls
            tvi.command.add("Float", function()
                view:open_float({
                    lines = { "Waiting" },
                    on_key = function(float)
                        local started, err = doc:open_vcs_diff({on_complete = function(count, why)
                            local got = why and why.kind or count
                            assert(got == "base_path_missing" or got == 1)
                            float:close()
                            result, calls = got, (calls or 0) + 1
                        end})
                        assert(started and err == nil)
                    end
                })
            end)
            tvi.command.add("Succeeded", function() assert(calls == 1 and result == 1) end)
            tvi.command.add("Missing", function() assert(calls == 1 and result == "base_path_missing") end)
        "#,
        );
        assert!(!h.draw());
        let body_mode = if basis.is_some() {
            Mode::Normal
        } else {
            h.dispatch(&mut InputQueue::default(), KeyCode::Char('v'));
            Mode::Visual
        };
        h.lua("Float");
        h.dispatch(&mut InputQueue::default(), KeyCode::F(2));
        h.work().complete(Ok(basis));
        let mut reload = h.watcher_without_os();
        assert!(h.handoff(&mut reload, 65));
        assert!(h.session.borrow().floats.active().is_some());
        assert!(h.draw());
        assert!(h.session.borrow().floats.active().is_none());
        assert_eq!(h.session.borrow().app.mode(), body_mode);
        assert!(!h.handoff(&mut reload, 65) && !h.draw());
        h.lua(if basis.is_some() {
            "Succeeded"
        } else {
            "Missing"
        });
    }
}

#[test]
fn owned_comparison_reuses_right_assets_and_adopts_mermaid_with_the_new_frame() {
    let text = "![local](pic.png)\n\n```mermaid\nflowchart TD\n A --> B\n```\n";
    let h = Harness::new(text, "");
    image::DynamicImage::new_rgb8(12, 12)
        .save(h.dir.path().join("pic.png"))
        .unwrap();
    let mode = ImageMode::Kitty {
        cell_width: 8,
        cell_height: 16,
    };
    {
        let mut state = h.session.borrow_mut();
        state.image_mode = mode;
        state.renderer = Some(
            crate::mermaid::Mermaid::scripted(|_, _, _| Ok(image::DynamicImage::new_rgba8(32, 32)))
                .with_cache(h.dir.path().join("diagram-cache")),
        );
        assert_eq!(state.open_vcs_diff(Ok(None)), Ok(true));
    }
    h.work().complete(Ok(Some(text)));
    let mut reload = h.watcher_without_os();
    assert!(h.handoff_with_mode(&mut reload, 65, mode));
    assert!(h.snapshot().base.images.is_empty());
    let (local, old_frame) = {
        let mut state = h.session.borrow_mut();
        let display = state.display();
        let local = display.images[0].as_ref().unwrap().clone();
        let old_frame = state.vcs_diff.frame().unwrap().clone();
        state.sync_mermaid_viewport(mermaid::Viewport::new(ui::comparison_work_width(65), mode));
        (local, old_frame)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut state = h.session.borrow_mut();
        if let Some(updates) = state.mermaid_jobs.poll() {
            state.receive_mermaid(updates);
            break;
        }
        drop(state);
        assert!(
            Instant::now() < deadline,
            "fixture conversion did not finish"
        );
        thread::sleep(Duration::from_millis(1));
    }
    let frames = h.control_frames();
    assert!(!h.handoff_with_mode(&mut reload, 65, mode));
    {
        let mut state = h.session.borrow_mut();
        assert!(Rc::ptr_eq(&old_frame, state.vcs_diff.frame().unwrap()));
        assert_eq!(state.display().images.len(), 1);
    }
    frames.borrow_mut().pop_front().unwrap().finish();
    assert!(h.handoff_with_mode(&mut reload, 65, mode));
    let mut state = h.session.borrow_mut();
    assert!(!Rc::ptr_eq(&old_frame, state.vcs_diff.frame().unwrap()));
    let after = state.display();
    assert_eq!(after.images.iter().flatten().count(), 2);
    assert!(Arc::ptr_eq(&local, after.images[0].as_ref().unwrap()));
    assert_eq!(after.document.diagram_sources.len(), 1);
}

#[test]
fn a_ready_frame_does_not_restore_an_old_query_or_an_old_search_selection() {
    let padding = "Context.\n\n".repeat(30);
    let work = format!("First plant.\n\nnew hunk\n\nSecond plant.\n\n{padding}");
    let base = work.replace("new hunk", "old hunk");
    let saved = format!("{work}Last plant.\n");
    let mut h = Harness::new(&work, "");
    assert!(!h.draw());
    let mut reload = h.watcher_without_os();
    assert_eq!(h.session.borrow_mut().open_vcs_diff(Ok(None)), Ok(true));
    h.work().complete(Ok(Some(&base)));
    assert!(h.handoff(&mut reload, 65));
    assert!(!h.draw());
    let mut keys = InputQueue::default();
    for ch in "/new".chars() {
        h.dispatch(&mut keys, KeyCode::Char(ch));
    }
    h.dispatch(&mut keys, KeyCode::Enter);
    assert!(!h.draw());

    let frames = h.control_frames();
    fs::write(&h.path, &saved).unwrap();
    reload.queue_change_for_test(h.session.borrow().app.display_epoch(), Instant::now());
    assert!(!h.handoff(&mut reload, 65));
    h.work().refresh();
    assert!(!h.handoff(&mut reload, 65));
    frames.borrow_mut().pop_front().unwrap().finish();
    for ch in "/plant".chars() {
        h.dispatch(&mut keys, KeyCode::Char(ch));
    }
    h.dispatch(&mut keys, KeyCode::Enter);
    assert!(!h.draw());
    assert!(!h.handoff(&mut reload, 65));
    h.assert_body(&work);

    let (selected, top) = {
        let before = h.session.borrow().app.search_selection().unwrap().0;
        h.dispatch(&mut keys, KeyCode::Char('n'));
        assert!(!h.draw());
        let state = h.session.borrow();
        let selected = state.app.search_selection().unwrap().0;
        assert_ne!(selected, before);
        (selected, state.app.top_row())
    };
    frames.borrow_mut().pop_front().unwrap().finish();
    assert!(h.handoff(&mut reload, 65));
    assert!(!h.draw());
    h.assert_body(&saved);
    let state = h.session.borrow();
    assert_eq!(state.app.search_query(), "plant");
    assert_eq!(state.app.search_selection(), Some((selected, 3)));
    assert_eq!(state.app.top_row(), top);
}

#[test]
#[ignore = "manual timing with a fixture checkout and a test terminal; no latency thresholds"]
fn measure_ui_dispatch_and_latest_visible_frame() {
    fn measure(
        h: &mut Harness,
        reload: &mut watch::Reload,
        begin: impl FnOnce(&Harness, &mut watch::Reload),
    ) {
        let (display, managed) = {
            let mut state = h.session.borrow_mut();
            (state.display(), state.vcs_diff.frame().cloned())
        };
        let normal = managed
            .is_none()
            .then(|| markdown_frame_layout(&display, None, 65, ImageMode::Text));
        let old = managed
            .as_ref()
            .map(|frame| &frame.layout)
            .or(normal.as_ref())
            .unwrap();
        let mut keys = InputQueue::default();
        let mut count = 0;
        let mut max_dispatch = Duration::ZERO;
        let mut max_preparation_wait = Duration::ZERO;
        let started = Instant::now();
        begin(h, reload);
        let accepted = started.elapsed();
        let switch_key_queued = loop {
            let now = Instant::now();
            keys.dispatch(
                Some(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                &h.session,
                &h.runtime,
                old,
                old.body_search_text(),
            );
            max_dispatch = max_dispatch.max(now.elapsed());
            count += 1;
            let queued = Instant::now();
            if h.handoff(reload, 65) {
                break queued;
            }
            h.terminal
                .draw(|frame| h.session.borrow_mut().draw(frame, old, &h.runtime))
                .unwrap();
            max_preparation_wait = max_preparation_wait.max(queued.elapsed());
            thread::sleep(Duration::from_millis(1));
        };
        let commit = started.elapsed();
        drop(normal);
        drop(managed);
        drop(display);
        assert!(!h.draw());
        let ready = started.elapsed();
        // A key queued before adoption cannot be dispatched until the new frame has drawn.
        let switch_wait = switch_key_queued.elapsed();
        h.dispatch(&mut keys, KeyCode::Down);
        eprintln!(
            "accepted={accepted:?} dispatches={count} max_dispatch={max_dispatch:?} max_preparation_wait={max_preparation_wait:?} switch_wait={switch_wait:?} to_commit={commit:?} to_draw={ready:?}",
        );
    }

    let mut basis = String::new();
    let mut rewritten = String::new();
    for i in 0..4_000 {
        writeln!(
            basis,
            "Section {i} — a representative Markdown paragraph in 日本語.\n"
        )
        .unwrap();
        writeln!(
            rewritten,
            "Replacement {i}: fresh text with another phrase.\n"
        )
        .unwrap();
    }
    let mut h = Harness::new(&basis, "");
    assert!(!h.draw());
    let frozen = Arc::new(basis.clone());
    h.session
        .borrow_mut()
        .vcs_diff
        .set_launcher(Box::new(move |work, cancelled| {
            let frozen = frozen.clone();
            jobs::spawn_with(work, cancelled, move |_| Ok(Some((*frozen).clone())))
        }));
    h.session
        .borrow_mut()
        .vcs_diff
        .set_presentation_launcher(jobs::presentation::spawn);
    eprintln!("first open: {} bytes, 4000 blocks", basis.len());
    let mut reload = h.watcher_without_os();
    assert!(!h.handoff(&mut reload, 65));
    measure(&mut h, &mut reload, |h, _| {
        assert_eq!(h.session.borrow_mut().open_vcs_diff(Ok(None)), Ok(true));
    });
    let changed = basis.replacen("representative", "changed", 1);
    for (label, saves) in [
        ("one word", vec![changed.as_str()]),
        ("all paragraphs", vec![rewritten.as_str()]),
        (
            "four rapid saves",
            vec![changed.as_str(), &basis, &rewritten, &basis],
        ),
    ] {
        eprintln!("{label}: {} saves", saves.len());
        measure(&mut h, &mut reload, |h, reload| {
            for text in &saves {
                h.patch(text);
                assert!(!h.handoff(reload, 65));
            }
        });
        h.assert_body(saves.last().unwrap());
    }
    let mut keys = InputQueue::default();
    for ch in "/Section".chars() {
        h.dispatch(&mut keys, KeyCode::Char(ch));
    }
    h.dispatch(&mut keys, KeyCode::Enter);
    assert!(!h.draw());
    assert_eq!(h.session.borrow().app.search_selection().unwrap().1, 4_000);
    eprintln!("one word with active search: 4000 matches");
    measure(&mut h, &mut reload, |h, reload| {
        h.patch(&changed);
        assert!(!h.handoff(reload, 65));
    });
    assert_eq!(h.session.borrow().app.search_selection().unwrap().1, 4_000);
}
