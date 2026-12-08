use std::{cell::Cell, fs, io};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::{
    app::Mode,
    ui::{
        float::Floats,
        input::{Input, InputAction},
    },
};

use super::*;

#[derive(Default)]
struct TestHost {
    view: Cell<u64>,
    closed: Cell<bool>,
    document: Cell<Option<DocumentInfo>>,
    floats: RefCell<Floats>,
    opened_files: RefCell<Vec<(u64, PathBuf)>>,
    source_lines: RefCell<Vec<i64>>,
    raw_markdown: Cell<bool>,
    refuse_markdown_toggle: Cell<bool>,
    notices: Cell<usize>,
}

impl TestHost {
    fn shows(&self) {
        self.document.set(Some(DocumentInfo { epoch: 1 }));
    }
}

impl Host for TestHost {
    fn leave_visual(&self, view: u64) -> Result<bool, String> {
        self.document(view).map(|_| false)
    }

    fn cursor_position(&self, _view: u64) -> Result<Option<Position>, String> {
        Ok(None)
    }

    fn current_view(&self) -> Result<u64, String> {
        Ok(self.view.get())
    }

    fn notify(&self, _message: &str) {
        self.notices.set(self.notices.get() + 1);
    }

    fn document(&self, view: u64) -> Result<Option<DocumentInfo>, String> {
        if view != 0 || self.closed.get() {
            return Err("view is closed".into());
        }
        Ok(self.document.get())
    }

    fn document_path(&self, _view: u64) -> Result<PathBuf, String> {
        Ok(std::env::temp_dir().join("displayed"))
    }

    fn project_root(&self, _view: u64, _markers: &[String]) -> Result<PathBuf, String> {
        Ok(std::env::temp_dir())
    }

    fn links(&self, _view: u64) -> Result<Vec<LuaLink>, String> {
        Ok(Vec::new())
    }

    fn resolve_link(&self, view: u64, id: u64) -> Result<PathBuf, String> {
        match (view, id) {
            (0, 1) => Ok(std::env::temp_dir().join("resolved.md")),
            _ => Err("unknown link".into()),
        }
    }

    fn open_file(&self, view: u64, path: &Path) -> Result<(), String> {
        self.opened_files.borrow_mut().push((view, path.to_owned()));
        Ok(())
    }

    fn scroll_to_line(&self, view: u64, line: i64) -> Result<(), String> {
        if view != 0 {
            return Err("view is closed".into());
        }
        self.source_lines.borrow_mut().push(line);
        Ok(())
    }

    fn toggle_markdown_view(&self, _view: u64) -> Result<(), String> {
        if self.refuse_markdown_toggle.get() {
            return Err("toggle refused".into());
        }
        self.raw_markdown.set(!self.raw_markdown.get());
        Ok(())
    }

    fn open_vcs_diff(
        &self,
        _view: u64,
        _callback: Result<Option<VcsDiffCallback>, String>,
    ) -> Result<bool, String> {
        Err("no comparison backend".into())
    }

    fn close_vcs_diff(&self, view: u64) -> Result<(), String> {
        self.document(view).map(|_| ())
    }

    fn step_vcs_diff(&self, view: u64, _reverse: bool) -> Result<bool, String> {
        self.document(view).map(|_| false)
    }

    fn open_float(&self, view: u64, options: FloatOptions) -> Result<u64, String> {
        self.floats.borrow_mut().open(view, options)
    }

    fn update_float(&self, view: u64, float: u64, options: FloatOptions) -> Result<(), String> {
        self.floats.borrow_mut().update(view, float, options)
    }

    fn close_float(&self, view: u64, float: u64) -> Result<(), String> {
        self.floats.borrow_mut().close(view, float)
    }
}

#[test]
fn command_add_reserves_builtins_and_uses_case_sensitive_names() -> mlua::Result<()> {
    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    runtime
        .lua
        .load(
            r##"
        local add = tvi.command.add
        local callback = function() error("called during registration") end
        for _, name in ipairs({"q", "quit", "help", "noh", "nohlsearch"}) do
            assert(not pcall(add, name, callback), name)
        end
        assert(select("#", add("Help", callback)) == 0)
        assert(not pcall(add, "Help", callback))
        assert(select("#", add("HELP", callback, {})) == 0)
    "##,
        )
        .exec()
}

#[test]
fn command_add_rejects_invalid_arguments_without_registering() -> mlua::Result<()> {
    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    runtime
        .lua
        .load(
            r##"
        local add = tvi.command.add
        local callback = function() end
        assert(not pcall(add))
        for _, name in ipairs({123, "", ":bad", "bad:name", " bad", "bad ", "two words",
                "two\twords", "two\u{3000}words", "bad\0name", string.char(255)}) do
            assert(not pcall(add, name, callback), name)
        end
        assert(not pcall(add, "Test"))
        assert(not pcall(add, "Test", {}))
        assert(not pcall(add, "Test", callback, false))
        assert(not pcall(add, "Test", callback, {}, nil))
        for _, types in ipairs({"md", {"markdown"}, {".txt"}, {"normal"}, {42},
                {kind = "md"}, {[0] = "md"}, {[1] = "md", [3] = "md"}}) do
            assert(not pcall(add, "Test", callback, {document_types = types}))
        end
        assert(select("#", add("Test", callback, {document_types = {"md"}})) == 0)
    "##,
        )
        .exec()
}

#[test]
fn local_listener_reports_bind_errors_and_rebinds_after_close_or_failed_init()
-> Result<(), Box<dyn std::error::Error>> {
    use std::net::{Ipv4Addr, TcpListener};

    let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = reserved.local_addr()?.port();
    let host = Rc::new(TestHost::default());
    let runtime = Runtime::new(host.clone());
    runtime.install_api()?;
    runtime.lua.globals().set("port", port)?;
    runtime
        .lua
        .load(
            r#"
        local noop = function() end
        for _, invalid in ipairs({0, -1, 65536, 1.5, 1.0, '80', false}) do
            local handle, err = tvi.net.listen_local(invalid, noop)
            assert(handle == nil and err:find('integer', 1, true))
        end
        local handle, err = tvi.net.listen_local(port, noop)
        assert(handle == nil and err:find('cannot listen', 1, true))
    "#,
        )
        .exec()?;
    drop(reserved);
    runtime
        .lua
        .load(
            r#"
        local noop = function() end
        local first = assert(tvi.net.listen_local(port, noop))
        assert(tvi.net.listen_local(port, noop) == nil)
        first:close()
        first:close()
        local second = assert(tvi.net.listen_local(port, noop))
        first:close()
        assert(tvi.net.listen_local(port, noop) == nil)
        second:close()
    "#,
        )
        .exec()?;
    let scratch = Scratch::new()?;
    let init = scratch.0.join("init.lua");
    fs::write(
        &init,
        format!("assert(tvi.net.listen_local({port}, function() end)); error('init failed')"),
    )?;
    let (_fallback, error) = Runtime::load_from(host, Some(init));
    assert!(error.is_some_and(|error| error.contains("init failed")));
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    drop(socket);
    runtime
        .lua
        .load("assert(tvi.net.listen_local(port, function() end))")
        .exec()?;
    drop(runtime);
    let _socket = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    Ok(())
}

#[test]
fn local_listener_stops_callbacks_in_the_same_poll_after_close()
-> Result<(), Box<dyn std::error::Error>> {
    use std::{
        io::Write,
        net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
        time::{Duration, Instant},
    };
    let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = reserved.local_addr()?;
    drop(reserved);
    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    runtime.lua.globals().set("port", address.port())?;
    runtime
        .lua
        .load(
            r#"
        calls = 0
        local handle
        handle = assert(tvi.net.listen_local(port, function(payload)
            assert(payload == 'one' or payload == 'two')
            calls = calls + 1
            handle:close()
            error('callback error is isolated')
        end))
    "#,
        )
        .exec()?;
    for line in [b"one\n", b"two\n"] {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
        stream.write_all(line)?;
        stream.shutdown(Shutdown::Write)?;
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while !runtime.poll_net(Instant::now(), || true) {
        assert!(Instant::now() < deadline, "no callback");
        std::thread::yield_now();
    }
    assert!(!runtime.poll_net(Instant::now(), || true));
    assert_eq!(runtime.lua.globals().get::<u32>("calls")?, 1);
    Ok(())
}

#[test]
fn scroll_to_line_accepts_only_lua_integers_and_returns_nothing() -> mlua::Result<()> {
    let host = Rc::new(TestHost::default());
    host.shows();
    let runtime = Runtime::new(host.clone());
    runtime.install_api()?;
    runtime.lua.load(r##"
        doc = tvi.ui.current_view():document()
        for _, line in ipairs({ "120", 120.0, 120.5, {}, true, function() end }) do
            local ok, err = pcall(doc.scroll_to_line, doc, line)
            assert(not ok and tostring(err):find("scroll_to_line: line must be an integer", 1, true))
        end
        for _, args in ipairs({table.pack(), table.pack(nil)}) do
            local ok, err = pcall(doc.scroll_to_line, doc, table.unpack(args, 1, args.n))
            assert(not ok and tostring(err):find("scroll_to_line: line must be an integer", 1, true))
        end
        for _, line in ipairs({0, math.mininteger, math.maxinteger}) do
            assert(select("#", doc:scroll_to_line(line)) == 0)
        end
    "##).exec()?;
    assert_eq!(*host.source_lines.borrow(), [0, i64::MIN, i64::MAX]);

    host.closed.set(true);
    runtime
        .lua
        .load(
            r#"
        local ok, err = pcall(doc.scroll_to_line, doc, 1)
        assert(not ok and tostring(err):find("view is closed", 1, true))
        local path, path_err = doc:path()
        assert(path == nil and path_err == "view is closed")
        assert(not pcall(function() return tvi.ui.current_view():document() end))
    "#,
        )
        .exec()?;
    assert_eq!(host.source_lines.borrow().len(), 3);
    Ok(())
}

#[test]
fn view_returns_a_markdown_handle_or_nil() -> mlua::Result<()> {
    let host = Rc::new(TestHost::default());
    let runtime = Runtime::new(host.clone());
    runtime.install_api()?;
    runtime.lua.load(r##"
        view = tvi.ui.current_view()
        assert(type(view.open_file) == "function" and type(view.open_float) == "function")
        for _, name in ipairs({"path", "project_root", "links", "resolve_link", "scroll_to_line"}) do
            assert(view[name] == nil, name)
        end
        local doc = view:document()
        assert(doc == nil and select("#", view:document()) == 1)
    "##).exec()?;

    host.shows();
    runtime
        .lua
        .load(
            r##"
        md = view:document()
        assert(type(md) == "userdata" and md:type() == "md")
        assert(select("#", view:document()) == 1)
        assert(md:path() and md:project_root() and #md:links() == 0 and md:resolve_link(1))
    "##,
        )
        .exec()?;
    Ok(())
}

#[test]
fn markdown_toggle_has_exact_results_and_checks_arguments_and_handle() -> mlua::Result<()> {
    let host = Rc::new(TestHost::default());
    host.shows();
    let runtime = Runtime::new(host.clone());
    runtime.install_api()?;
    runtime
        .lua
        .load(
            r#"
        doc = tvi.ui.current_view():document()
        for _, call in ipairs({
            function() doc:toggle_markdown_view(nil) end,
            function() doc:toggle_markdown_view("raw") end,
        }) do
            local ok, err = pcall(call)
            assert(not ok and tostring(err):find("expected no arguments", 1, true))
        end
    "#,
        )
        .exec()?;
    assert!(!host.raw_markdown.get());
    for raw in [true, false] {
        runtime
            .lua
            .load(
                r#"
            local result = table.pack(doc:toggle_markdown_view())
            assert(result.n == 2 and result[1] == true and result[2] == nil)
        "#,
            )
            .exec()?;
        assert_eq!(host.raw_markdown.get(), raw);
    }
    host.refuse_markdown_toggle.set(true);
    runtime
        .lua
        .load(
            r#"
        local result = table.pack(doc:toggle_markdown_view())
        assert(result.n == 2 and result[1] == false and result[2] == "toggle refused")
    "#,
        )
        .exec()?;
    assert!(!host.raw_markdown.get());
    host.document.set(Some(DocumentInfo { epoch: 2 }));
    runtime.lua.load(r#"
        assert(tvi.ui.current_view():document():type() == "md")
        local result = table.pack(doc:toggle_markdown_view())
        assert(result.n == 2 and result[1] == false and result[2] == "document is no longer displayed")
    "#).exec()?;
    assert_eq!(host.notices.get(), 0);
    Ok(())
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> io::Result<Self> {
        for suffix in 0..100 {
            let path =
                std::env::temp_dir().join(format!("tvi-lua-{}-{suffix}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other("could not allocate Lua test directory"))
    }

    fn init(&self, script: &str) -> io::Result<PathBuf> {
        let path = self.0.join("init.lua");
        fs::write(&path, script)?;
        Ok(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("could not clean {}: {error}", self.0.display());
        }
    }
}

#[test]
fn colorscheme_validates_atomically_and_replaces_overrides() -> mlua::Result<()> {
    use crate::colorscheme::Group;
    use ratatui::style::{Color, Modifier, Style};

    let (runtime, diagnostic) = Runtime::unconfigured(Rc::new(TestHost::default()));
    assert_eq!(diagnostic, None);
    runtime
        .lua
        .load(
            r##"
        local set = tvi.colorscheme.set
        set({ ["ui.status"] = { fg = "#1aB2c3", reverse = false } })
        local invalid = {
            { false, "styles" },
            { { [1] = {} }, "group key" },
            { { typo = {} }, "typo" },
            { { ["ui.status"] = true }, "ui.status" },
            { { ["ui.status"] = { [1] = false } }, "attribute key" },
            { { ["ui.status"] = { bold = 1 } }, "ui.status.bold" },
            { { ["ui.status"] = { fg = 1 } }, "ui.status.fg" },
            { { ["ui.status"] = { fg = "cyan " } }, "ui.status.fg" },
            { { ["ui.status"] = { fg = "#12" } }, "ui.status.fg" },
            { { ["ui.status"] = { fg = "#+12345" } }, "ui.status.fg" },
            { { ["ui.status"] = { fg = string.char(255) } }, "ui.status.fg" },
            { { ["ui.status"] = { color = "cyan" } }, "ui.status.color" },
        }
        for _, case in ipairs(invalid) do
            local ok, err = pcall(set, case[1])
            assert(not ok and tostring(err):find(case[2], 1, true), tostring(err))
        end
    "##,
        )
        .exec()?;
    let builtin = Style::new().add_modifier(Modifier::REVERSED);
    assert_eq!(
        runtime.colorscheme().apply(Group::Status, builtin),
        Style::new()
            .fg(Color::Rgb(0x1a, 0xb2, 0xc3))
            .remove_modifier(Modifier::REVERSED)
    );
    runtime
        .lua
        .load(
            r#"
        tvi.colorscheme.set({ ["ui.prompt"] = { fg = "default", bg = "bright_red" } })
    "#,
        )
        .exec()?;
    assert_eq!(runtime.colorscheme().apply(Group::Status, builtin), builtin);
    assert_eq!(
        runtime
            .colorscheme()
            .apply(Group::Prompt, Style::new().fg(Color::Blue)),
        Style::new().fg(Color::Reset).bg(Color::LightRed),
    );
    runtime.lua.load("tvi.colorscheme.set({})").exec()?;
    assert_eq!(
        runtime.colorscheme().apply(Group::Prompt, Style::new()),
        Style::new()
    );
    Ok(())
}

#[test]
fn plugin_tests() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let runner = root.join("plugins/tests/testrunner.lua");
    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    config::install_searcher(&runtime.lua, &root.join("init.lua"))?;
    config::source_chunk(&runtime.lua, &runner, &fs::read(&runner)?).exec()?;
    Ok(())
}

#[test]
fn leave_visual_reports_a_closed_view_as_a_lua_error() -> mlua::Result<()> {
    let host = Rc::new(TestHost::default());
    let (runtime, diagnostic) = Runtime::unconfigured(host.clone());
    assert_eq!(diagnostic, None);
    runtime
        .lua
        .load("view = tvi.ui.current_view(); assert(not view:leave_visual())")
        .exec()?;
    host.closed.set(true);
    runtime
        .lua
        .load(
            r#"
        local ok, err = pcall(function() view:leave_visual() end)
        assert(not ok and tostring(err):find("view is closed", 1, true))
    "#,
        )
        .exec()
}

#[test]
fn overlay_handles_are_independent_of_the_float_and_expire_on_close() -> mlua::Result<()> {
    use ratatui::layout::Rect;

    let (runtime, diagnostic) = Runtime::unconfigured(Rc::new(TestHost::default()));
    assert_eq!(diagnostic, None);
    runtime
        .lua
        .load(
            r#"
        overlay = tvi.ui.open_overlay({ lines = {"日本語", "next"} })
        assert(not pcall(tvi.ui.open_overlay, {}))
        assert(not pcall(function() overlay:update({ anchor = "top_left", lines = {1} }) end))
        local float = tvi.ui.current_view():open_float({})
        float:close()
    "#,
        )
        .exec()?;
    let bounds = Rect::new(2, 3, 20, 6);
    assert_eq!(
        runtime.overlay().map(|overlay| overlay.area(bounds)),
        Some(Rect::new(14, 3, 8, 3))
    );
    runtime
        .lua
        .load(
            r#"
        overlay:update({ anchor = "bottom_left", border = false, lines = {"a"} })
    "#,
        )
        .exec()?;
    assert_eq!(
        runtime.overlay().map(|overlay| overlay.area(bounds)),
        Some(Rect::new(2, 8, 1, 1))
    );
    runtime
        .lua
        .load(
            r#"
        overlay:close()
        local replacement = tvi.ui.open_overlay({ anchor = "bottom_right", title = "x" })
        overlay:close()
        assert(not pcall(function() overlay:update({}) end))
        replacement:update({ title = "" })
    "#,
        )
        .exec()?;
    assert_eq!(
        runtime.overlay().map(|overlay| overlay.area(bounds)),
        Some(Rect::new(19, 7, 3, 2))
    );
    Ok(())
}

#[test]
fn json_structures_round_trip_and_invalid_values_are_rejected() -> mlua::Result<()> {
    let (runtime, diagnostic) = Runtime::unconfigured(Rc::new(TestHost::default()));
    assert_eq!(diagnostic, None);
    let (wire, encoded): (String, String) = runtime
        .lua
        .load(
            r##"
        local json = tvi.json
        local wire = [[{"data":["字\n\t\"\\",null,[],{}],"done":true}]]
        local parsed = json.decode(wire)
        assert(parsed.data[1] == "字\n\t\"\\")
        assert(parsed.data[2] == json.null and parsed.done)
        local encoded = json.encode(parsed)
        assert(not pcall(json.decode, "{}\n{}"))
        assert(not pcall(json.decode, string.char(34, 255, 34)))
        assert(not pcall(json.encode, { "a", [3] = "b" }))
        assert(not pcall(json.encode, { "a", field = true }))
        local cycle = {}
        cycle[1] = cycle
        assert(not pcall(json.encode, cycle))
        return wire, encoded
    "##,
        )
        .eval()?;
    let expected: serde_json::Value = serde_json::from_str(&wire).map_err(mlua::Error::external)?;
    let actual: serde_json::Value =
        serde_json::from_str(&encoded).map_err(mlua::Error::external)?;
    assert_eq!(actual, expected);
    Ok(())
}

fn normal_mapping(runtime: &Runtime, keys: &[KeyCode]) -> Option<u64> {
    let keymap = runtime.keymap();
    let mut input = Input::default();
    let (last, prefixes) = keys
        .split_last()
        .expect("mapping must have at least one key");
    for &prefix in prefixes {
        assert_eq!(
            input.dispatch(
                KeyEvent::new(prefix, KeyModifiers::NONE),
                Mode::Normal,
                false,
                &keymap
            ),
            None
        );
    }
    input
        .dispatch(
            KeyEvent::new(*last, KeyModifiers::NONE),
            Mode::Normal,
            false,
            &keymap,
        )
        .map(|dispatch| match dispatch.action {
            InputAction::Lua(id) => id,
            action => panic!("expected a Normal Lua mapping, got {action:?}"),
        })
}

#[test]
fn default_leader_expands_to_space_at_each_token() -> Result<(), Box<dyn std::error::Error>> {
    use KeyCode::Char;

    let config = Scratch::new()?;
    let init = config.init(
        r#"
        assert(package.loaded["plugins.files"] == nil)
        local map = tvi.keymap
        map.set("normal", "z<Leader><Leader>x", function() tvi.ui.notify("space") end)
        local ok, err = pcall(map.set_leader, "<F3>")
        assert(not ok and tostring(err):find("already used", 1, true))
        "#,
    )?;
    let host = Rc::new(TestHost::default());
    let (runtime, diagnostic) = Runtime::load_from(host.clone(), Some(init));
    assert_eq!(diagnostic, None);
    let id = normal_mapping(&runtime, &[Char('z'), Char(' '), Char(' '), Char('x')])
        .ok_or("expected the Space leader mapping")?;
    runtime.run_mapping(id)?;
    assert_eq!(host.notices.get(), 1);
    Ok(())
}

#[test]
fn failed_leader_registrations_do_not_lock_and_expanded_keys_conflict()
-> Result<(), Box<dyn std::error::Error>> {
    use KeyCode::{Char, F};

    let config = Scratch::new()?;
    let init = config.init(
        r#"
        local map = tvi.keymap
        local function action() end
        local function rejects(mode, keys, reason)
            local ok, err = pcall(map.set, mode, keys, action)
            assert(not ok and tostring(err):find(reason, 1, true), tostring(err))
        end
        map.set("normal", "<Space>x", action)
        rejects("normal", "<Leader>x", "registered mapping")
        map.set_leader("g")
        rejects("normal", "<Leader>g", "built-in mapping")
        for _, mode in ipairs({ "visual", "command", "search" }) do
            rejects(mode, "<Leader>x", "only available in Normal")
        end
        assert(not pcall(map.set, "normal", "<Leader><Invalid>", action))
        map.set_leader("<F3>")
        map.set("normal", "<Leader>x", action)
        rejects("normal", "<F3>x", "registered mapping")
        "#,
    )?;
    let (runtime, diagnostic) = Runtime::load_from(Rc::new(TestHost::default()), Some(init));
    assert_eq!(diagnostic, None);
    assert!(normal_mapping(&runtime, &[F(3), Char('x')]).is_some());
    assert!(normal_mapping(&runtime, &[Char(' '), Char('x')]).is_some());
    Ok(())
}

#[test]
fn set_leader_rejects_invalid_keys_without_changing_the_previous_key()
-> Result<(), Box<dyn std::error::Error>> {
    let config = Scratch::new()?;
    let init = config.init(
        r#"
        local map = tvi.keymap
        map.set_leader("<F3>")
        for _, key in ipairs({
            "", "xy", "<F2><Up>", "<Esc>", "<S-Esc>", "f", "F", "<S-f>",
            "<Bogus>", "<Up", "<Leader>", string.char(255), 7, false, {}
        }) do
            assert(not pcall(map.set_leader, key), tostring(key))
        end
        assert(not pcall(map.set_leader))
        map.set("normal", "<Leader>x", function() end)
        "#,
    )?;
    let (runtime, diagnostic) = Runtime::load_from(Rc::new(TestHost::default()), Some(init));
    assert_eq!(diagnostic, None);
    assert!(normal_mapping(&runtime, &[KeyCode::F(3), KeyCode::Char('x')]).is_some());
    Ok(())
}

#[test]
fn set_leader_is_unavailable_from_a_post_startup_callback_even_if_unlocked()
-> Result<(), Box<dyn std::error::Error>> {
    let config = Scratch::new()?;
    let init = config.init(
        r#"
        local map = tvi.keymap
        map.set("normal", "<F2>", function()
            local ok, err = pcall(map.set_leader, "<F3>")
            assert(not ok and tostring(err):find("only available during configuration", 1, true))
            map.set("normal", "<Leader>x", function() end)
        end)
        "#,
    )?;
    let (runtime, diagnostic) = Runtime::load_from(Rc::new(TestHost::default()), Some(init));
    assert_eq!(diagnostic, None);
    let id = normal_mapping(&runtime, &[KeyCode::F(2)]).ok_or("expected F2 mapping")?;
    runtime.run_mapping(id)?;
    assert!(normal_mapping(&runtime, &[KeyCode::Char(' '), KeyCode::Char('x')]).is_some());
    Ok(())
}

#[test]
fn config_relative_module_can_register_a_mapping_that_uses_a_captured_view()
-> Result<(), Box<dyn std::error::Error>> {
    let config = Scratch::new()?;
    fs::create_dir(config.0.join("modules"))?;
    fs::write(
        config.0.join("modules/action.lua"),
        r#"
        tvi.keymap.set_leader("<F3>")
        local view = tvi.ui.current_view()
        return function()
            local path = assert(view:document():resolve_link(1))
            assert(view:open_file(path))
        end
        "#,
    )?;
    let init = config.init(
        r#"
        local action = require("modules.action")
        tvi.keymap.set("normal", "<Leader>z", action)
        "#,
    )?;
    let host = Rc::new(TestHost::default());
    host.shows();
    let (runtime, diagnostic) = Runtime::load_from(host.clone(), Some(init));
    assert_eq!(diagnostic, None);
    host.view.set(17);
    let id = normal_mapping(&runtime, &[KeyCode::F(3), KeyCode::Char('z')])
        .ok_or("expected the configured leader mapping")?;
    runtime.run_mapping(id)?;
    assert_eq!(
        &*host.opened_files.borrow(),
        &[(0, std::env::temp_dir().join("resolved.md"))]
    );
    Ok(())
}

#[test]
fn broken_config_closes_its_float_and_discards_partial_mappings()
-> Result<(), Box<dyn std::error::Error>> {
    let config = Scratch::new()?;
    let init = config.init(
        r#"
        local view = tvi.ui.current_view()
        tvi.keymap.set_leader("<F3>")
        tvi.keymap.set("normal", "<Leader>z", function() error("discard me") end)
        view:open_float({})
        finalizer = setmetatable({}, { __gc = function() view:open_float({}) end })
        tvi.keymap.set("normal", "gg", function() end)
        "#,
    )?;
    let host = Rc::new(TestHost::default());
    let (runtime, diagnostic) = Runtime::load_from(host.clone(), Some(init));
    let diagnostic = diagnostic.ok_or("expected a configuration diagnostic")?;
    assert!(diagnostic.starts_with("init.lua:"));
    assert!(diagnostic.contains("built-in mapping"));
    assert_eq!(host.floats.borrow().active(), None);
    assert_eq!(
        normal_mapping(&runtime, &[KeyCode::F(3), KeyCode::Char('z')]),
        None
    );
    runtime
        .lua
        .load(
            r#"
        assert(package.loaded["plugins.files"] == nil)
        tvi.keymap.set("normal", "<Leader>z", function() end)
        "#,
        )
        .exec()?;
    assert!(normal_mapping(&runtime, &[KeyCode::Char(' '), KeyCode::Char('z')]).is_some());
    Ok(())
}

#[test]
fn startup_and_callback_diagnostics_show_the_reason_before_source_details()
-> Result<(), Box<dyn std::error::Error>> {
    let config = Scratch::new()?;
    fs::write(config.0.join("test_module.lua"), "error('module problem')")?;
    let init = config.init("require('test_module')")?;
    let host = Rc::new(TestHost::default());
    let (_, diagnostic) = Runtime::load_from(host.clone(), Some(init));
    assert_eq!(
        diagnostic.as_deref().and_then(|text| text.lines().next()),
        Some("init.lua: module problem (test_module.lua:1)")
    );
    let init =
        config.init("tvi.keymap.set('normal', 'gl', function() error('mapping problem') end)")?;
    let (runtime, diagnostic) = Runtime::load_from(host, Some(init));
    assert_eq!(diagnostic, None);
    let id = normal_mapping(&runtime, &[KeyCode::Char('g'), KeyCode::Char('l')])
        .ok_or("expected gl mapping")?;
    assert_eq!(
        runtime
            .run_mapping(id)
            .err()
            .as_deref()
            .and_then(|text| text.lines().next()),
        Some("mapping problem (init.lua:1)")
    );
    Ok(())
}

#[test]
fn a_non_regular_config_file_is_reported() -> io::Result<()> {
    let config = Scratch::new()?;
    let init = config.0.join("init.lua");
    fs::create_dir(&init)?;
    let (_, diagnostic) = Runtime::load_from(Rc::new(TestHost::default()), Some(init));
    assert_eq!(diagnostic.as_deref(), Some("init.lua: not a regular file"));
    Ok(())
}

#[test]
fn os_exit_reports_a_configuration_error_instead_of_terminating() -> io::Result<()> {
    let config = Scratch::new()?;
    let init = config.init("os.exit(42)")?;
    let (_, diagnostic) = Runtime::load_from(Rc::new(TestHost::default()), Some(init));
    assert_eq!(
        diagnostic.as_deref().and_then(|text| text.lines().next()),
        Some("init.lua: os.exit is unavailable while tvi is running")
    );
    Ok(())
}

#[test]
fn process_passes_literal_arguments_and_cwd_and_preserves_nul_stdout()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = Scratch::new()?;
    let cwd = scratch.0.join("資料 space");
    fs::create_dir(&cwd)?;
    fs::write(cwd.join("cwd-marker"), "process fixture")?;

    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    let exe = std::env::current_exe()?;
    runtime
        .lua
        .globals()
        .set("exe", exe.to_str().ok_or("non-UTF-8 test executable")?)?;
    runtime
        .lua
        .globals()
        .set("cwd", cwd.to_str().ok_or("non-UTF-8 scratch path")?)?;
    runtime
        .lua
        .load(
            r#"
        local result = assert(tvi.process.run(exe, {
            cwd = cwd,
            args = { "--ignored", "--nocapture", "--exact", "lua::tests::process_fixture",
                     "tvi-cwd-fixture", '資料 a "quoted" & |' },
        }))
        assert(result.ok and result.code == 0, result.stdout)
        assert(result.stdout:find("TVI\0fixture", 1, true), result.stdout)
    "#,
        )
        .exec()?;
    Ok(())
}

#[test]
#[ignore = "run in a child test harness as a process fixture"]
fn process_fixture() -> io::Result<()> {
    use std::io::Write as _;

    let args: Vec<_> = std::env::args().collect();
    if args.iter().any(|arg| arg == "tvi-cwd-fixture") {
        assert_eq!(
            args.last().map(String::as_str),
            Some("資料 a \"quoted\" & |")
        );
        assert_eq!(fs::read_to_string("cwd-marker")?, "process fixture");
        io::stdout().write_all(b"TVI\0fixture")?;
    }
    Ok(())
}

#[test]
fn process_distinguishes_missing_executable_invalid_cwd_and_nonzero_exit()
-> Result<(), Box<dyn std::error::Error>> {
    let scratch = Scratch::new()?;
    let runtime = Runtime::new(Rc::new(TestHost::default()));
    runtime.install_api()?;
    let exe = std::env::current_exe()?;
    let missing = scratch.0.join("missing.exe");
    let bad_cwd = scratch.0.join("no-directory");
    for (key, path) in [("exe", exe), ("missing", missing), ("bad_cwd", bad_cwd)] {
        runtime
            .lua
            .globals()
            .set(key, path.to_str().ok_or("non-UTF-8 test path")?)?;
    }
    runtime
        .lua
        .load(
            r#"
        local result, err = tvi.process.run(missing, {})
        assert(result == nil and err.kind == "not_found")
        result, err = tvi.process.spawn(missing)
        assert(result == nil and err.kind == "not_found")
        result, err = tvi.process.run(exe, { cwd = bad_cwd })
        assert(result == nil and err.kind == "cwd")
        result, err = tvi.process.spawn(exe, { cwd = bad_cwd })
        assert(result == nil and err.kind == "cwd")
        result, err = tvi.process.run(exe, { args = { "--tvi-invalid-argument" } })
        assert(result and not result.ok and result.code ~= 0 and err == nil)
    "#,
        )
        .exec()?;
    Ok(())
}

#[test]
fn closing_during_callback_or_from_host_expires_only_that_float()
-> Result<(), Box<dyn std::error::Error>> {
    let host = Rc::new(TestHost::default());
    let runtime = Runtime::new(host.clone());
    runtime.install_api()?;
    runtime
        .lua
        .load(
            r#"
        local view = tvi.ui.current_view()
        original = view:open_float({
          on_key = function(float, key)
            assert(key.name == "Down" and key.text == nil)
            float:close()
            view:open_float({ on_key = function() error("replacement callback") end })
          end,
        })
    "#,
        )
        .exec()?;
    let (view, original) = host.floats.borrow().active().ok_or("expected a float")?;
    let send = |float| {
        runtime.run_float_key(
            view,
            float,
            PluginKey {
                name: "Down".into(),
                text: None,
            },
        )
    };
    send(original)?;
    let (_, replacement) = host
        .floats
        .borrow()
        .active()
        .ok_or("expected a replacement")?;
    assert_ne!(original, replacement);
    runtime
        .lua
        .load("assert(not pcall(function() original:update({}) end))")
        .exec()?;
    send(original)?;
    let error = send(replacement).err().ok_or("expected a callback error")?;
    assert!(error.contains("replacement callback"));
    host.close_float(view, replacement)?;
    runtime.forget_float(replacement);
    send(replacement)?;
    Ok(())
}
