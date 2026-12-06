use super::*;
use KeyCode::{Char, Enter, Esc};

fn enter_command(
    keys: &mut InputQueue,
    session: &RefCell<Session>,
    runtime: &Runtime,
    input: &str,
    finish: KeyCode,
) {
    let sequence = std::iter::once(Char(':'))
        .chain(input.chars().map(Char))
        .chain(std::iter::once(finish));
    for code in sequence {
        assert!(keys.dispatch(
            Some(KeyEvent::new(code, KeyModifiers::NONE)),
            session,
            runtime,
            &[],
            "",
        ));
    }
    assert_eq!(session.borrow().app.mode(), Mode::Normal, "{input}");
    assert!(!session.borrow().app.should_quit(), "{input}");
}

#[test]
fn lua_commands_dispatch_once_and_remain_usable_after_callback_errors() -> Result<(), Box<dyn Error>>
{
    let scratch = Scratch::new()?;
    let init = scratch.init(
        r##"
        local add = tvi.command.add
        local calls, followups = 0, 0
        add("Run", function(...)
            assert(select("#", ...) == 0)
            assert(not tvi.ui.current_view():leave_visual())
            calls = calls + 1
            add("Followup", function() followups = followups + 1 end)
            return false, "ignored"
        end, {document_types = {"md"}})
        add("Broken", function() error("command callback failed") end)
        add("CheckZero", function() assert(calls == 0 and followups == 0) end)
        add("CheckOnce", function() assert(calls == 1 and followups == 0) end)
        add("CheckFinal", function() assert(calls == 1 and followups == 1) end)
    "##,
    )?;
    let session = Rc::new(RefCell::new(Session::new(Document::new(
        "note.md".into(),
        String::new(),
        "note.md".into(),
        Vec::new(),
    ))));
    let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
    assert_eq!(diagnostic, None);
    let mut keys = InputQueue::default();
    let mut command = |name, finish| enter_command(&mut keys, &session, &runtime, name, finish);
    command("Run", Esc);
    assert_eq!(session.borrow().app.notice(), None);
    for invalid in ["run", "Run arg", "Missing"] {
        command(invalid, Enter);
        assert_eq!(session.borrow().app.notice(), Some("Unknown command"));
    }
    assert!(runtime.run_command("CheckZero", DocumentKind::Markdown)?);
    command("Run", Enter);
    assert_eq!(session.borrow().app.notice(), None);
    assert!(runtime.run_command("CheckOnce", DocumentKind::Markdown)?);

    command("Broken", Enter);
    assert!(
        session
            .borrow()
            .app
            .notice()
            .is_some_and(|notice| notice.contains("command callback failed"))
    );
    command("Followup", Enter);
    assert_eq!(session.borrow().app.notice(), None);
    assert!(runtime.run_command("CheckFinal", DocumentKind::Markdown)?);
    Ok(())
}

#[cfg(windows)]
#[test]
fn lua_commands_filter_the_document_displayed_at_execution() -> Result<(), Box<dyn Error>> {
    let scratch = Scratch::new()?;
    let init = scratch.init(
        r#"
        local add = tvi.command.add
        local calls = {Md = 0, Pdf = 0, Any = 0, EmptyOpts = 0, Either = 0, Neither = 0}
        local function counter(name)
            return function() calls[name] = calls[name] + 1 end
        end
        add("Md", counter("Md"), {document_types = {"md"}})
        add("Pdf", counter("Pdf"), {document_types = {"pdf"}})
        add("Any", counter("Any"))
        add("EmptyOpts", counter("EmptyOpts"), {})
        add("Either", counter("Either"), {document_types = {"md", "pdf"}})
        add("Neither", counter("Neither"), {document_types = {}})
        add("CheckMarkdown", function()
            assert(calls.Md == 1 and calls.Pdf == 0 and calls.Neither == 0)
            assert(calls.Any == 1 and calls.EmptyOpts == 1 and calls.Either == 1)
        end)
        add("CheckPdf", function()
            assert(calls.Md == 1 and calls.Pdf == 1 and calls.Neither == 0)
            assert(calls.Any == 2 and calls.EmptyOpts == 2 and calls.Either == 2)
        end)
    "#,
    )?;
    let session = Rc::new(RefCell::new(Session::new(Document::new(
        "markdown.pdf".into(),
        String::new(),
        "markdown.pdf".into(),
        Vec::new(),
    ))));
    let (runtime, diagnostic) = Runtime::load_from(session.clone(), Some(init));
    assert_eq!(diagnostic, None);
    let mut keys = InputQueue::default();
    let mut command = |name, allowed| {
        enter_command(&mut keys, &session, &runtime, name, Enter);
        assert_eq!(
            session.borrow().app.notice(),
            if allowed {
                None
            } else {
                Some("Unknown command")
            },
            "{name}",
        );
    };
    for (name, allowed) in [("Md", true), ("Pdf", false), ("Neither", false)] {
        command(name, allowed);
    }
    for name in ["Any", "EmptyOpts", "Either"] {
        command(name, true);
    }
    assert!(runtime.run_command("CheckMarkdown", DocumentKind::Markdown)?);

    let path = scratch.0.join("fixture.pdf");
    fs::write(&path, pdf_format::fixtures::two_pages())?;
    let mut worker = pdf_format::Worker::default();
    let page = worker
        .submit(move |renderer| renderer.open(&path))
        .map_err(io::Error::from)?
        .recv_timeout(Duration::from_secs(10))?
        .map_err(io::Error::from)?;
    session
        .borrow_mut()
        .app
        .open_document(Document::pdf("pdf.md".into(), page, 1.0));
    for (name, allowed) in [("Md", false), ("Pdf", true), ("Neither", false)] {
        command(name, allowed);
    }
    for name in ["Any", "EmptyOpts", "Either"] {
        command(name, true);
    }
    assert!(runtime.run_command("CheckPdf", DocumentKind::Pdf)?);
    Ok(())
}
