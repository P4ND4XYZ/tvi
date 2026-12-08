use std::{
    io::{self, IsTerminal, Stdout, Write},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crossterm::{
    cursor::Show,
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{Terminal, backend::CrosstermBackend};

use crate::logging::{self, Level};

#[cfg(unix)]
mod unix;

pub type Screen = Terminal<CrosstermBackend<Stdout>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageMode {
    Text,
    Kitty { cell_width: u16, cell_height: u16 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "only Windows queries cell sizes")
)]
pub(crate) enum CellSizeStatus {
    Ready,
    Pending,
    Unconfirmed,
}

impl ImageMode {
    fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Kitty { .. } => "kitty",
        }
    }
}

fn failure(
    operation: &'static str,
    mode: Option<ImageMode>,
    reason: &'static str,
    action: &'static str,
    os_code: Option<i32>,
) {
    let mut fields = serde_json::json!({"operation":operation, "reason":reason, "action":action});
    if let Some(mode) = mode {
        fields["image_mode"] = mode.label().into();
    }
    if let Some(code) = os_code {
        fields["os_code"] = code.into();
    }
    logging::emit(
        if action == "fallback" {
            Level::Warn
        } else {
            Level::Error
        },
        "terminal.failed",
        fields,
    );
}

pub(crate) fn check<T>(
    result: io::Result<T>,
    operation: &'static str,
    mode: Option<ImageMode>,
    action: &'static str,
) -> io::Result<T> {
    result.inspect_err(|error| {
        failure(
            operation,
            mode,
            logging::io_reason(error),
            action,
            error.raw_os_error(),
        );
    })
}

pub fn next_image_id() -> u32 {
    static IDS: std::sync::OnceLock<AtomicU32> = std::sync::OnceLock::new();
    let next = IDS.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos();
        AtomicU32::new((nanos ^ std::process::id()).max(1))
    });
    loop {
        let id = next.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

pub fn delete_images(ids: impl IntoIterator<Item = u32>) -> io::Result<()> {
    let mut ids = ids.into_iter().peekable();
    if ids.peek().is_none() {
        return Ok(());
    }
    let mut output = io::stdout().lock();
    for id in ids {
        write!(output, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
    }
    output.flush()
}

/// 明示的な復元でエラーを返し、巻き戻し時にも Drop から復元を試みる。
#[derive(Default)]
struct Restore {
    raw: bool,
    screen: bool,
    cursor: bool,
    image_mode: Option<ImageMode>,
}

impl Restore {
    fn run(&mut self) -> io::Result<()> {
        let mut output = io::stdout();
        let screen = if self.screen {
            let result = check(
                execute!(output, LeaveAlternateScreen),
                "leave_screen",
                self.image_mode,
                "restore",
            );
            self.screen = result.is_err();
            result
        } else {
            Ok(())
        };
        let cursor = if self.cursor {
            let result = check(
                execute!(output, Show),
                "show_cursor",
                self.image_mode,
                "restore",
            );
            self.cursor = result.is_err();
            result
        } else {
            Ok(())
        };
        let raw = if self.raw {
            let result = check(
                terminal::disable_raw_mode(),
                "disable_raw_mode",
                self.image_mode,
                "restore",
            );
            self.raw = result.is_err();
            result
        } else {
            Ok(())
        };
        screen.and(cursor).and(raw)
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        // 戻り値を返せない巻き戻し時と、明示的な復元の失敗分だけ再試行する。
        drop(self.run());
    }
}

pub fn with_screen(run: impl FnOnce(&mut Screen, &mut Input) -> io::Result<()>) -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        failure(
            "preflight",
            None,
            "interactive_terminal_required",
            "exit",
            None,
        );
        return Err(io::Error::other("interactive terminal required"));
    }

    // Install before enabling raw mode, and keep the handlers through restoration.
    #[cfg(unix)]
    let shutdown = unix::ShutdownSignals::install()?;
    let mut restore = Restore::default();
    let mut diagnostic = None;
    let result = (|| {
        #[cfg(unix)]
        if shutdown.requested() {
            return Ok(());
        }
        restore.raw = true;
        check(terminal::enable_raw_mode(), "enable_raw_mode", None, "exit")?;
        let mut output = io::stdout();
        // 端末への書き込みが一部完了してからエラーになる場合も復元する。
        restore.screen = true;
        restore.cursor = true;
        check(
            execute!(output, EnterAlternateScreen),
            "enter_screen",
            None,
            "exit",
        )?;
        let mut screen = check(
            Terminal::new(CrosstermBackend::new(output)),
            "create_screen",
            None,
            "exit",
        )?;
        let mut input = Input::new();
        check(
            input.enable_paste(),
            "enable_paste",
            Some(input.image_mode()),
            "exit",
        )?;
        #[cfg(unix)]
        {
            input.shutdown = Some(shutdown.flag());
        }
        restore.image_mode = Some(input.image_mode());
        let result = if input.exit_requested() {
            Ok(())
        } else {
            run(&mut screen, &mut input)
        };
        diagnostic = Some(input.image_mode());
        result
    })();
    let restored = restore.run();
    if std::env::var("TVI_IMAGE_DIAGNOSTICS").as_deref() == Ok("1")
        && let Some(mode) = diagnostic
    {
        eprintln!("tvi: image mode: {mode:?}");
    }
    match (result, restored) {
        (Err(run_error), Err(restore_error)) => Err(io::Error::other(format!(
            "{run_error}; terminal restoration failed: {restore_error}"
        ))),
        (Ok(()), Err(error)) => Err(io::Error::other(format!(
            "terminal restoration failed: {error}"
        ))),
        (result, Ok(())) => result,
    }
}

pub struct Input {
    bracketed_paste: bool,
    #[cfg(unix)]
    shutdown: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(windows)]
    console: Option<windows::ConsoleInput>,
    #[cfg(windows)]
    native_keys: windows::NativeRepeats,
}

impl Input {
    fn new() -> Self {
        let input = Self {
            bracketed_paste: false,
            #[cfg(unix)]
            shutdown: None,
            #[cfg(windows)]
            console: windows::ConsoleInput::probe(),
            #[cfg(windows)]
            native_keys: windows::NativeRepeats::default(),
        };
        let mode = input.image_mode();
        let reason = match mode {
            ImageMode::Kitty { .. } => "kitty_probe_confirmed",
            ImageMode::Text => "image_capability_not_confirmed",
        };
        logging::emit(
            Level::Debug,
            "terminal.image_mode",
            serde_json::json!({
                "mode":mode.label(), "reason":reason,
            }),
        );
        input
    }

    pub fn image_mode(&self) -> ImageMode {
        #[cfg(windows)]
        if let Some(console) = &self.console
            && let Some(mode) = console.image_mode()
        {
            return mode;
        }
        ImageMode::Text
    }

    pub fn refresh_cell_size(&mut self) {
        #[cfg(windows)]
        if let Some(console) = &mut self.console {
            console.refresh_cell_size();
        }
    }

    /// Unlike `image_mode()`, this cannot treat a cached size as confirmed after a resize.
    pub(crate) fn confirmed_cell_size(&mut self) -> CellSizeStatus {
        #[cfg(windows)]
        if let Some(console) = &mut self.console {
            return console.confirmed_cell_size();
        }
        CellSizeStatus::Ready
    }

    fn enable_paste(&mut self) -> io::Result<()> {
        #[cfg(windows)]
        if self.console.is_none() {
            // The native console backend does not decode bracketed VT input.
            return Ok(());
        }
        self.bracketed_paste = true;
        execute!(io::stdout(), EnableBracketedPaste)
    }

    pub fn exit_requested(&self) -> bool {
        #[cfg(unix)]
        {
            self.shutdown
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Relaxed))
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub(crate) fn read_input(&mut self, request: InputRead) -> io::Result<BufferedInput> {
        let mode = Some(self.image_mode());
        #[cfg(windows)]
        if let Some(console) = &mut self.console {
            return check(console.read_input(request), "input", mode, "exit");
        }
        let mut event = read_event(request.timeout());
        if matches!(request, InputRead::Buffered) && matches!(event, Ok(BufferedInput::Empty)) {
            // Some console records don't produce a crossterm Event. A zero-time
            // read can return None after consuming only such a record.
            #[cfg(windows)]
            let pending = windows::input_pending();
            #[cfg(unix)]
            let pending = unix::input_pending();
            event = pending.map(|pending| {
                if pending {
                    BufferedInput::Pending
                } else {
                    BufferedInput::Empty
                }
            });
        }
        if self.exit_requested() {
            return Ok(BufferedInput::Empty);
        }
        #[cfg(windows)]
        let event = event.map(|input| self.native_keys.classify(input));
        check(event, "input", mode, "exit")
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        if self.bracketed_paste {
            drop(check(
                execute!(io::stdout(), DisableBracketedPaste),
                "disable_paste",
                Some(self.image_mode()),
                "restore",
            ));
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum InputRead {
    Buffered,
    Wait(Duration),
}

impl InputRead {
    fn timeout(self) -> Duration {
        match self {
            // Crossterm's Unix tty backend skips even its internal buffered
            // events with a zero timeout; use the smallest positive poll.
            #[cfg(unix)]
            Self::Buffered => Duration::from_millis(1),
            #[cfg(windows)]
            Self::Buffered => Duration::ZERO,
            Self::Wait(timeout) => timeout,
        }
    }
}

pub(crate) enum BufferedInput {
    Empty,
    Pending,
    Event(Event),
}

#[cfg(all(test, windows))]
pub(crate) fn queued_vt_events(chunks: &[&str]) -> std::collections::VecDeque<Event> {
    windows::queued_events(chunks)
}

#[cfg(all(test, windows))]
pub(crate) use windows::VtTestInput;

#[cfg(all(test, windows))]
#[test]
fn truecolor_without_kitty_uses_text() {
    const CHILD: &str = "TVI_TEST_TRUECOLOR_WITHOUT_KITTY";
    if std::env::var_os(CHILD).is_some() {
        assert_eq!(Input::new().image_mode(), ImageMode::Text);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "terminal::truecolor_without_kitty_uses_text"])
        .env(CHILD, "1")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn read_event(timeout: Duration) -> io::Result<BufferedInput> {
    // Resize が配送されない端末でも、呼び出し元が定期的に寸法を確認できるようにする。
    if !event::poll(timeout)? {
        return Ok(BufferedInput::Empty);
    }
    Ok(match event::read()? {
        event @ (Event::Key(_) | Event::Paste(_)) => BufferedInput::Event(event),
        _ => BufferedInput::Pending,
    })
}

#[cfg(windows)]
fn report_console_error(operation: &'static str, mode: Option<ImageMode>, action: &'static str) {
    drop(check(
        Err::<(), _>(io::Error::last_os_error()),
        operation,
        mode,
        action,
    ));
}

// ReadConsoleInputW の合成 VT レコードを通常の Win32 キーと混ぜずに振り分ける。
#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows コンソールモードと入力レコードの操作には Win32 API が必要"
)]
mod windows {
    use std::{collections::VecDeque, thread, time::Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use windows_sys::Win32::{
        Foundation::{HANDLE, INVALID_HANDLE_VALUE},
        System::Console::{
            ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode,
            GetNumberOfConsoleInputEvents, GetStdHandle, INPUT_RECORD, KEY_EVENT,
            PeekConsoleInputW, ReadConsoleInputW, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleMode,
        },
    };

    use super::{
        BufferedInput, CellSizeStatus, Duration, Event, ImageMode, InputRead, IsTerminal, Write,
        io, next_image_id,
    };

    const CELL_QUERY: &str = "\x1b[16t";
    const PROBE_BUDGET: Duration = Duration::from_millis(160);
    const ESCAPE_WAIT: Duration = Duration::from_millis(25);

    pub(super) fn input_pending() -> io::Result<bool> {
        let mut count = 0;
        // SAFETY: the current console handle is borrowed; count is a writable u32.
        if unsafe { GetNumberOfConsoleInputEvents(GetStdHandle(STD_INPUT_HANDLE), &raw mut count) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(count != 0)
    }

    #[derive(Default)]
    pub(super) struct NativeRepeats(u8);

    impl NativeRepeats {
        // crossterm's native Windows parser reports key-up but calls repeated
        // key-downs Press. VT characters bypass this release-based tracking.
        pub(super) fn classify(&mut self, input: BufferedInput) -> BufferedInput {
            let BufferedInput::Event(Event::Key(mut key)) = input else {
                return input;
            };
            let bit = match key.code {
                KeyCode::Char('l' | 'L') => 1,
                KeyCode::Char('o' | 'O') => 2,
                KeyCode::Char('d' | 'D') => 4,
                KeyCode::Char('f' | 'F') => 8,
                _ => return input,
            };
            if key.kind == KeyEventKind::Release {
                self.0 &= !bit;
            } else {
                if self.0 & bit != 0 {
                    key.kind = KeyEventKind::Repeat;
                }
                self.0 |= bit;
            }
            BufferedInput::Event(Event::Key(key))
        }
    }

    pub(super) struct ConsoleInput {
        input: HANDLE,
        original_input_mode: u32,
        output: HANDLE,
        original_output_mode: u32,
        query_id: u32,
        startup: Option<Instant>,
        kitty_ok: bool,
        cells: Option<(u16, u16)>,
        resize_reply: Option<Instant>,
        last_resize_query: Option<Instant>,
        resize_pending: bool,
        resize_unconfirmed: bool,
        parser: VtInput,
        native_keys: NativeRepeats,
        keys: VecDeque<Event>,
    }

    impl ConsoleInput {
        pub(super) fn probe() -> Option<Self> {
            let var = |name| std::env::var(name).unwrap_or_default();
            if !io::stdin().is_terminal()
                || !io::stdout().is_terminal()
                || !virtual_candidate(
                    &var("TERM"),
                    &var("TERM_PROGRAM"),
                    &var("TERM_PROGRAM_VERSION"),
                    &var("WEZTERM_EXECUTABLE"),
                    &var("KITTY_WINDOW_ID"),
                    std::env::var_os("TMUX").is_some(),
                )
            {
                return None;
            }
            // SAFETY: std handles are borrowed for this foreground console session. The mode
            // pointers point to live u32 values, and mode changes are restored by Drop.
            let (input, original_input_mode, output, original_output_mode) = unsafe {
                let input = GetStdHandle(STD_INPUT_HANDLE);
                let output = GetStdHandle(STD_OUTPUT_HANDLE);
                let (mut im, mut om) = (0, 0);
                if [input, output]
                    .iter()
                    .any(|h| h.is_null() || *h == INVALID_HANDLE_VALUE)
                    || GetConsoleMode(input, &raw mut im) == 0
                    || GetConsoleMode(output, &raw mut om) == 0
                    || SetConsoleMode(input, im | ENABLE_VIRTUAL_TERMINAL_INPUT) == 0
                {
                    if !input.is_null()
                        && input != INVALID_HANDLE_VALUE
                        && !output.is_null()
                        && output != INVALID_HANDLE_VALUE
                    {
                        super::report_console_error("kitty_console_setup", None, "fallback");
                    }
                    return None;
                }
                if SetConsoleMode(output, om | ENABLE_VIRTUAL_TERMINAL_PROCESSING) == 0 {
                    super::report_console_error("kitty_console_output", None, "fallback");
                    if SetConsoleMode(input, im) == 0 {
                        super::report_console_error("restore_console_input", None, "restore");
                    }
                    return None;
                }
                (input, im, output, om)
            };
            let query_id = next_image_id();
            let deadline = Instant::now() + PROBE_BUDGET;
            let mut console = Self {
                input,
                original_input_mode,
                output,
                original_output_mode,
                query_id,
                startup: Some(deadline),
                kitty_ok: false,
                cells: None,
                resize_reply: None,
                last_resize_query: None,
                resize_pending: false,
                resize_unconfirmed: false,
                parser: VtInput::default(),
                native_keys: NativeRepeats::default(),
                keys: VecDeque::new(),
            };
            // Even on partial write or timeout keep the demultiplexer alive: a response may
            // already be in flight. Only a timely, matching OK plus cell size selects Kitty.
            let sent = send(format_args!(
                "\x1b_Gi={query_id},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\{CELL_QUERY}"
            ));
            if super::check(sent, "kitty_query", None, "fallback").is_ok() {
                while Instant::now() < deadline && console.image_mode().is_none() {
                    match super::check(console.pump(), "kitty_reply", None, "fallback") {
                        Ok(true) => {}
                        Ok(false) => thread::sleep(
                            deadline
                                .saturating_duration_since(Instant::now())
                                .min(Duration::from_millis(4)),
                        ),
                        Err(_) => break,
                    }
                }
            }
            console.startup = None;
            Some(console)
        }

        pub(super) fn image_mode(&self) -> Option<ImageMode> {
            let (cell_width, cell_height) = self.cells?;
            self.kitty_ok.then_some(ImageMode::Kitty {
                cell_width,
                cell_height,
            })
        }

        pub(super) fn refresh_cell_size(&mut self) {
            if self.image_mode().is_some() {
                self.resize_pending = true;
                self.resize_unconfirmed = true;
            }
        }

        pub(super) fn confirmed_cell_size(&mut self) -> CellSizeStatus {
            let now = Instant::now();
            // A replayed key bypasses the console pump. Do not postpone a due
            // query (and therefore its deadline) while processing replayed input.
            self.send_resize_if_due(now);
            self.cell_size_status(now)
        }

        fn cell_size_status(&self, now: Instant) -> CellSizeStatus {
            if self.image_mode().is_none() || !self.resize_unconfirmed {
                CellSizeStatus::Ready
            } else if self.resize_pending || self.resize_reply.is_some_and(|end| now < end) {
                CellSizeStatus::Pending
            } else {
                CellSizeStatus::Unconfirmed
            }
        }

        fn send_resize_if_due(&mut self, now: Instant) {
            if self.resize_pending
                && self
                    .last_resize_query
                    .is_none_or(|previous| now - previous >= PROBE_BUDGET)
            {
                self.resize_pending = false;
                self.last_resize_query = Some(now);
                self.resize_reply = super::check(
                    send(format_args!("{CELL_QUERY}")),
                    "query_cell_size",
                    self.image_mode(),
                    "fallback",
                )
                .is_ok()
                .then_some(now + PROBE_BUDGET);
            }
        }

        pub(super) fn read_input(&mut self, request: InputRead) -> io::Result<BufferedInput> {
            let end = Instant::now() + request.timeout();
            loop {
                if let Some(event) = self.keys.pop_front() {
                    return Ok(BufferedInput::Event(event));
                }
                let mode = self.image_mode();
                let consumed = self.pump()?;
                if matches!(request, InputRead::Buffered) {
                    return Ok(self.parser.buffered(&mut self.keys, consumed));
                }
                if let Some(event) = self.keys.pop_front() {
                    return Ok(BufferedInput::Event(event));
                }
                if self.image_mode() != mode {
                    return Ok(BufferedInput::Pending);
                }
                let now = Instant::now();
                if now >= end {
                    return Ok(BufferedInput::Empty);
                }
                if !consumed {
                    thread::sleep((end - now).min(Duration::from_millis(4)));
                }
            }
        }

        fn pump(&mut self) -> io::Result<bool> {
            let now = Instant::now();
            self.send_resize_if_due(now);
            // Peek, then consume only one record. crossterm's zero-time poll handles the
            // non-VT record at the head (including native keyboard layout and modifiers).
            let mut record = INPUT_RECORD::default();
            let mut count = 0;
            // SAFETY: valid borrowed console handle; one initialized record and count.
            if unsafe { PeekConsoleInputW(self.input, &raw mut record, 1, &raw mut count) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if count == 0 {
                // ConPTY queues a raw string as adjacent records. Do not treat time
                // spent processing already queued records as a gap in that string.
                self.parser.expire(now, &mut self.keys);
                return Ok(false);
            }
            if let Some(unit) = vt_unit(&record) {
                // SAFETY: sole reader in the foreground app; peek confirmed one record is
                // available. The buffers have capacity for exactly the requested record.
                if unsafe { ReadConsoleInputW(self.input, &raw mut record, 1, &raw mut count) } == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if let Some(reply) = self.parser.push(unit, now, &mut self.keys) {
                    self.accept_reply(reply, now);
                }
            } else if let BufferedInput::Event(event) = self
                .native_keys
                .classify(super::read_event(Duration::ZERO)?)
            {
                self.parser.flush_escape(&mut self.keys);
                self.keys.push_back(event);
            }
            Ok(true)
        }

        fn accept_reply(&mut self, reply: Reply, now: Instant) {
            match reply {
                Reply::Kitty(id)
                    if id == self.query_id && self.startup.is_some_and(|end| now < end) =>
                {
                    self.kitty_ok = true;
                }
                Reply::Cell(w, h)
                    if self.startup.is_some_and(|end| now < end)
                        || self.resize_reply.take().is_some_and(|end| now < end) =>
                {
                    self.cells = Some((w, h));
                    // A reply for an earlier size does not satisfy a newer resize
                    // that is still waiting to send its own query.
                    self.resize_unconfirmed = self.resize_pending;
                }
                _ => {}
            }
        }
    }

    impl Drop for ConsoleInput {
        fn drop(&mut self) {
            // SAFETY: handles are borrowed and valid for the duration of the screen session.
            // Restore even if probing or rendering did not succeed.
            unsafe {
                if SetConsoleMode(self.input, self.original_input_mode) == 0 {
                    super::report_console_error(
                        "restore_console_input",
                        self.image_mode(),
                        "restore",
                    );
                }
                if SetConsoleMode(self.output, self.original_output_mode) == 0 {
                    super::report_console_error(
                        "restore_console_output",
                        self.image_mode(),
                        "restore",
                    );
                }
            }
        }
    }

    fn send(query: std::fmt::Arguments<'_>) -> io::Result<()> {
        let mut output = io::stdout().lock();
        output.write_fmt(query).and_then(|()| output.flush())
    }

    fn virtual_candidate(
        term: &str,
        program: &str,
        version: &str,
        wezterm: &str,
        kitty: &str,
        tmux: bool,
    ) -> bool {
        if tmux || term == "dumb" || term.starts_with("screen") || term.starts_with("tmux") {
            return false;
        }
        let herdr = program == "herdr" && !wezterm.is_empty() && {
            let mut parts = version.split('.').map(str::parse::<u16>);
            matches!((parts.next(), parts.next(), parts.next(), parts.next()),
                (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None)
                if (major, minor, patch) >= (0, 9, 5))
        };
        herdr
            || (program != "herdr"
                && term == "xterm-kitty"
                && kitty.parse::<u32>().is_ok_and(|id| id > 0))
    }

    fn vt_unit(record: &INPUT_RECORD) -> Option<u16> {
        if record.EventType != KEY_EVENT as u16 {
            return None;
        }
        // SAFETY: EventType discriminates the union member, and UnicodeChar is the W result.
        let key = unsafe { record.Event.KeyEvent };
        (key.bKeyDown != 0
            && key.wVirtualKeyCode == 0
            && key.wVirtualScanCode == 0
            && key.dwControlKeyState == 0
            && key.wRepeatCount == 1)
            .then_some(unsafe { key.uChar.UnicodeChar })
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Reply {
        Kitty(u32),
        Cell(u16, u16),
    }

    #[derive(Default)]
    enum Sequence {
        #[default]
        Ground,
        Escape(Instant),
        Csi {
            body: String,
            ss3: bool,
            since: Instant,
        },
        ApcStart(Instant),
        Apc {
            body: String,
            st: bool,
            overflow: bool,
        },
        Paste {
            text: String,
            suffix: usize,
        },
    }

    #[derive(Default)]
    struct VtInput {
        sequence: Sequence,
        surrogate: Option<u16>,
        late_paste_start: Option<usize>,
    }

    impl VtInput {
        fn buffered(&self, keys: &mut VecDeque<Event>, consumed: bool) -> BufferedInput {
            if let Some(event) = keys.pop_front() {
                BufferedInput::Event(event)
            } else if consumed || self.waiting_for_input() {
                BufferedInput::Pending
            } else {
                BufferedInput::Empty
            }
        }

        fn waiting_for_input(&self) -> bool {
            self.surrogate.is_some()
                || self.late_paste_start.is_some_and(|matched| matched != 0)
                || matches!(
                    self.sequence,
                    Sequence::Escape(_) | Sequence::ApcStart(_) | Sequence::Paste { .. }
                )
                || matches!(&self.sequence, Sequence::Csi { body, ss3: false, .. } if "200".starts_with(body))
        }

        fn expire(&mut self, now: Instant, keys: &mut VecDeque<Event>) {
            match &self.sequence {
                Sequence::Escape(at) | Sequence::ApcStart(at) if now - *at >= ESCAPE_WAIT => {
                    self.flush_escape(keys);
                }
                // The query deadline controls acceptance, not framing. Once `ESC _ G`
                // or `CSI 6;` arrives, keep consuming the frame even past that deadline.
                // `CSI 6;` can also begin a modified PageDown; the final byte decides.
                Sequence::Csi { body, ss3, since }
                    if (*ss3 || (!body.starts_with("6;") && !"200".starts_with(body)))
                        && now - *since >= PROBE_BUDGET =>
                {
                    self.sequence = Sequence::Ground;
                }
                _ => {}
            }
        }

        fn flush_escape(&mut self, keys: &mut VecDeque<Event>) {
            match self.sequence {
                Sequence::Escape(_) => {
                    push_char(keys, '\x1b', KeyModifiers::NONE);
                    // A lone Esc may cancel safely, but its later paste tail
                    // must still be framed and never become individual keys.
                    self.late_paste_start = Some(0);
                }
                Sequence::ApcStart(_) => push_char(keys, '_', KeyModifiers::ALT),
                _ => return,
            }
            self.sequence = Sequence::Ground;
        }

        fn push(&mut self, unit: u16, now: Instant, keys: &mut VecDeque<Event>) -> Option<Reply> {
            if (0xd800..=0xdbff).contains(&unit) {
                self.surrogate = Some(unit);
                return None;
            }
            let lead = self.surrogate.take();
            let ch = if let Some(high) = lead
                && (0xdc00..=0xdfff).contains(&unit)
            {
                char::decode_utf16([high, unit]).next()?.ok()?
            } else {
                char::from_u32(u32::from(unit))?
            };
            if let Some(matched) = self.late_paste_start.take() {
                const TAIL: &[u8] = b"[200~";
                if ch == char::from(TAIL[matched]) {
                    if matched + 1 == TAIL.len() {
                        self.sequence = Sequence::Paste {
                            text: String::new(),
                            suffix: 0,
                        };
                    } else {
                        self.late_paste_start = Some(matched + 1);
                    }
                    return None;
                }
                for previous in &TAIL[..matched] {
                    push_char(keys, char::from(*previous), KeyModifiers::NONE);
                }
            }
            match &mut self.sequence {
                Sequence::Paste { text, suffix } => {
                    const END: &[u8] = b"\x1b[201~";
                    if u32::from(ch) == u32::from(END[*suffix]) {
                        *suffix += 1;
                        if *suffix == END.len() {
                            keys.push_back(Event::Paste(std::mem::take(text)));
                            self.sequence = Sequence::Ground;
                        }
                    } else {
                        text.extend(END[..*suffix].iter().copied().map(char::from));
                        if ch == '\x1b' {
                            *suffix = 1;
                        } else {
                            text.push(ch);
                            *suffix = 0;
                        }
                    }
                }
                Sequence::ApcStart(_) => {
                    if ch == 'G' {
                        self.sequence = Sequence::Apc {
                            body: String::from('G'),
                            st: false,
                            overflow: false,
                        };
                    } else {
                        self.flush_escape(keys);
                        return self.push(unit, now, keys);
                    }
                }
                Sequence::Apc { body, st, overflow } => {
                    if *st && ch == '\\' {
                        let response = (!*overflow).then(|| kitty_reply(body)).flatten();
                        self.sequence = Sequence::Ground;
                        return response;
                    }
                    *st = ch == '\x1b';
                    if body.len() < 512 && !*st {
                        body.push(ch);
                    } else if !*st {
                        *overflow = true;
                    }
                }
                Sequence::Csi { body, ss3, .. } => {
                    if ('@'..='~').contains(&ch) {
                        if !*ss3 && ch == '~' && body == "200" {
                            self.sequence = Sequence::Paste {
                                text: String::new(),
                                suffix: 0,
                            };
                            return None;
                        }
                        let reply = (!*ss3 && ch == 't').then(|| cell_reply(body)).flatten();
                        if let Some(key) = vt_special(body, ch) {
                            keys.push_back(Event::Key(key));
                        }
                        self.sequence = Sequence::Ground;
                        return reply;
                    }
                    if ch == '\x1b' {
                        self.sequence = Sequence::Escape(now);
                    } else if body.len() < 64 && (' '..='?').contains(&ch) {
                        body.push(ch);
                    } else if !(' '..='?').contains(&ch) {
                        self.sequence = Sequence::Ground;
                        push_char(keys, ch, KeyModifiers::NONE);
                    }
                }
                Sequence::Escape(_) => {
                    self.sequence = match ch {
                        '[' | 'O' => Sequence::Csi {
                            body: String::new(),
                            ss3: ch == 'O',
                            since: now,
                        },
                        '_' => Sequence::ApcStart(now),
                        '\x1b' => {
                            push_char(keys, ch, KeyModifiers::NONE);
                            Sequence::Escape(now)
                        }
                        _ => {
                            push_char(keys, ch, KeyModifiers::ALT);
                            Sequence::Ground
                        }
                    };
                }
                Sequence::Ground => {
                    if ch == '\x1b' {
                        self.sequence = Sequence::Escape(now);
                    } else {
                        push_char(keys, ch, KeyModifiers::NONE);
                    }
                }
            }
            None
        }
    }

    fn kitty_reply(body: &str) -> Option<Reply> {
        let (header, message) = body.strip_prefix('G')?.split_once(';')?;
        if message != "OK" {
            return None;
        }
        let mut ids = header
            .split(',')
            .filter_map(|field| field.strip_prefix("i="));
        let id = ids.next()?.parse().ok()?;
        ids.next().is_none().then_some(Reply::Kitty(id))
    }

    fn cell_reply(body: &str) -> Option<Reply> {
        let (height, width) = body.strip_prefix("6;")?.split_once(';')?;
        if ![height, width]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return None;
        }
        let (h, w) = (height.parse().ok()?, width.parse().ok()?);
        ((1..=128).contains(&h) && (1..=96).contains(&w)).then_some(Reply::Cell(w, h))
    }

    fn push_char(keys: &mut VecDeque<Event>, ch: char, mut modifiers: KeyModifiers) {
        let code = match ch {
            '\x1b' => KeyCode::Esc,
            '\x08' | '\x7f' => KeyCode::Backspace,
            '\r' | '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            '\x01'..='\x1a' => {
                modifiers |= KeyModifiers::CONTROL;
                KeyCode::Char(char::from(b'a' + ch as u8 - 1))
            }
            ch => {
                if ch.is_uppercase() {
                    modifiers |= KeyModifiers::SHIFT;
                }
                KeyCode::Char(ch)
            }
        };
        keys.push_back(Event::Key(KeyEvent::new(code, modifiers)));
    }

    #[cfg(test)]
    #[derive(Default)]
    pub(crate) struct VtTestInput {
        input: VtInput,
        events: VecDeque<Event>,
    }

    #[cfg(test)]
    impl VtTestInput {
        pub(crate) fn feed(&mut self, now: Instant, chunk: &str) {
            for unit in chunk.encode_utf16() {
                self.input.push(unit, now, &mut self.events);
            }
        }

        pub(crate) fn read(&mut self, now: Instant, request: InputRead) -> BufferedInput {
            self.input.expire(now, &mut self.events);
            match request {
                InputRead::Buffered => self.input.buffered(&mut self.events, false),
                InputRead::Wait(_) => self
                    .events
                    .pop_front()
                    .map_or(BufferedInput::Empty, BufferedInput::Event),
            }
        }
    }

    #[cfg(test)]
    pub(super) fn queued_events(chunks: &[&str]) -> VecDeque<Event> {
        let (mut input, mut events) = (VtInput::default(), VecDeque::new());
        for unit in chunks.iter().flat_map(|chunk| chunk.encode_utf16()) {
            input.push(unit, Instant::now(), &mut events);
        }
        events
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn feed(
            input: &mut VtInput,
            keys: &mut VecDeque<Event>,
            at: Instant,
            bytes: &str,
        ) -> Vec<Reply> {
            bytes
                .encode_utf16()
                .filter_map(|unit| input.push(unit, at, keys))
                .collect()
        }

        #[test]
        fn terminal_replies_are_separate_from_pending_keys_even_across_reads() {
            let (mut input, mut keys) = (VtInput::default(), VecDeque::new());
            let now = Instant::now();
            assert!(feed(&mut input, &mut keys, now, "j\x1b[A\x1b_Gi=31;O").is_empty());
            assert_eq!(
                feed(
                    &mut input,
                    &mut keys,
                    now,
                    "K\x1b\\\x1b[6;16;8t\x1b[6;0;8t\x1b_Gi=31;EINVAL\x1b\\k"
                ),
                [Reply::Kitty(31), Reply::Cell(8, 16)]
            );
            assert_eq!(
                keys.into_iter()
                    .filter_map(|event| match event {
                        Event::Key(key) => Some(key.code),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
                [KeyCode::Char('j'), KeyCode::Up, KeyCode::Char('k')]
            );
        }

        #[test]
        fn native_tracked_keys_require_release_between_presses() {
            for (ch, modifiers) in [
                ('l', KeyModifiers::NONE),
                ('o', KeyModifiers::NONE),
                ('d', KeyModifiers::NONE),
                ('f', KeyModifiers::NONE),
                ('F', KeyModifiers::SHIFT),
            ] {
                let mut keys = NativeRepeats::default();
                let mut classify = |kind| {
                    let input = BufferedInput::Event(Event::Key(KeyEvent::new_with_kind(
                        KeyCode::Char(ch),
                        modifiers,
                        kind,
                    )));
                    match keys.classify(input) {
                        BufferedInput::Event(Event::Key(key)) => key.kind,
                        _ => panic!("expected classified key"),
                    }
                };
                assert_eq!(classify(KeyEventKind::Press), KeyEventKind::Press, "{ch}");
                assert_eq!(classify(KeyEventKind::Press), KeyEventKind::Repeat, "{ch}");
                assert_eq!(
                    classify(KeyEventKind::Release),
                    KeyEventKind::Release,
                    "{ch}"
                );
                assert_eq!(classify(KeyEventKind::Press), KeyEventKind::Press, "{ch}");
            }
        }

        #[test]
        fn split_late_replies_are_framed_without_eating_following_keys() {
            let now = Instant::now();
            let late = now + PROBE_BUDGET + Duration::from_millis(10);
            for (prefix, suffix, expected) in [
                ("\x1b_Gi=31;OK\x1b", "\\j", Reply::Kitty(31)),
                ("\x1b[6;", "16;8tj", Reply::Cell(8, 16)),
            ] {
                let (mut input, mut keys) = (VtInput::default(), VecDeque::new());
                assert!(feed(&mut input, &mut keys, now, prefix).is_empty());
                input.expire(late, &mut keys);
                assert!(keys.is_empty());
                assert_eq!(feed(&mut input, &mut keys, late, suffix), [expected]);
                assert_eq!(
                    keys,
                    [Event::Key(KeyEvent::new(
                        KeyCode::Char('j'),
                        KeyModifiers::NONE
                    ))]
                );
            }
        }

        #[test]
        fn lone_escape_does_not_wait_for_probe_deadline() {
            let (mut input, mut keys) = (VtInput::default(), VecDeque::new());
            let now = Instant::now();
            assert!(feed(&mut input, &mut keys, now, "\x1b").is_empty());
            input.expire(now + ESCAPE_WAIT, &mut keys);
            assert_eq!(
                keys,
                [Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))]
            );
        }

        #[test]
        fn chooses_kitty_only_after_both_matching_timely_replies() {
            let now = Instant::now();
            let end = now + PROBE_BUDGET;
            let mut console = std::mem::ManuallyDrop::new(ConsoleInput {
                input: std::ptr::null_mut(),
                original_input_mode: 0,
                output: std::ptr::null_mut(),
                original_output_mode: 0,
                query_id: 31,
                startup: Some(end),
                kitty_ok: false,
                cells: None,
                resize_reply: None,
                last_resize_query: None,
                resize_pending: false,
                resize_unconfirmed: false,
                parser: VtInput::default(),
                native_keys: NativeRepeats::default(),
                keys: VecDeque::new(),
            });
            console.accept_reply(Reply::Cell(10, 24), end);
            assert!(console.cells.is_none());
            console.accept_reply(Reply::Cell(8, 16), now);
            console.accept_reply(Reply::Kitty(32), now);
            console.accept_reply(Reply::Kitty(31), end);
            assert!(console.image_mode().is_none());
            console.accept_reply(Reply::Kitty(31), now);
            assert_eq!(
                console.image_mode(),
                Some(ImageMode::Kitty {
                    cell_width: 8,
                    cell_height: 16
                })
            );
            console.startup = None;
            console.accept_reply(Reply::Cell(12, 24), end);
            assert_eq!(console.cells, Some((8, 16)));
            console.resize_reply = Some(end + PROBE_BUDGET);
            console.accept_reply(Reply::Cell(12, 24), end);
            assert_eq!(console.cells, Some((12, 24)));
        }

        #[test]
        fn restore_requires_a_timely_cell_reply_for_the_latest_observed_resize() {
            let now = Instant::now();
            let end = now + PROBE_BUDGET;
            let mut console = std::mem::ManuallyDrop::new(ConsoleInput {
                input: std::ptr::null_mut(),
                original_input_mode: 0,
                output: std::ptr::null_mut(),
                original_output_mode: 0,
                query_id: 31,
                startup: None,
                kitty_ok: true,
                cells: Some((8, 16)),
                resize_reply: None,
                last_resize_query: None,
                resize_pending: false,
                resize_unconfirmed: false,
                parser: VtInput::default(),
                native_keys: NativeRepeats::default(),
                keys: VecDeque::new(),
            });
            let start = |c: &mut ConsoleInput, at| {
                c.resize_pending = false; // substitute only writing the query to the terminal
                c.resize_reply = Some(at + PROBE_BUDGET);
            };

            assert_eq!(console.cell_size_status(now), CellSizeStatus::Ready);
            console.refresh_cell_size();
            assert_eq!(console.cell_size_status(now), CellSizeStatus::Pending);
            start(&mut console, now);
            assert_eq!(console.cell_size_status(now), CellSizeStatus::Pending);
            assert_eq!(console.cell_size_status(end), CellSizeStatus::Unconfirmed);
            console.accept_reply(Reply::Cell(12, 24), end); // too late
            assert_eq!(console.cell_size_status(end), CellSizeStatus::Unconfirmed);
            assert_eq!(console.cells, Some((8, 16))); // existing display fallback

            console.refresh_cell_size();
            start(&mut console, end);
            console.refresh_cell_size(); // another resize before the older reply
            console.accept_reply(Reply::Cell(12, 24), end);
            assert_eq!(console.cell_size_status(end), CellSizeStatus::Pending);
            start(&mut console, end);
            // Even an unchanged size can now be confirmed.
            console.accept_reply(Reply::Cell(12, 24), end);
            assert_eq!(console.cell_size_status(end), CellSizeStatus::Ready);
            assert_eq!(console.cells, Some((12, 24)));
        }

        #[test]
        fn ordinary_wezterm_is_not_treated_as_the_known_virtual_placement_route() {
            assert!(virtual_candidate(
                "xterm-256color",
                "herdr",
                "0.9.5",
                "wezterm-gui.exe",
                "",
                false
            ));
            assert!(virtual_candidate("xterm-kitty", "", "", "", "1", false));
            for (program, version, tmux) in [
                ("WezTerm", "", false),
                ("herdr", "0.9.4", false),
                ("herdr", "0.9.5", true),
            ] {
                assert!(!virtual_candidate(
                    "xterm-256color",
                    program,
                    version,
                    "wezterm-gui.exe",
                    "",
                    tmux
                ));
            }
        }
    }

    fn vt_special(body: &str, final_char: char) -> Option<KeyEvent> {
        let (parameter, modifiers) = if let Some((first, mask)) = body.split_once(';') {
            (first, mask.parse::<u8>().ok()?.checked_sub(1)?)
        } else {
            (body, 0)
        };
        let mut flags = KeyModifiers::NONE;
        if modifiers & 1 != 0 {
            flags |= KeyModifiers::SHIFT;
        }
        if modifiers & 2 != 0 {
            flags |= KeyModifiers::ALT;
        }
        if modifiers & 4 != 0 {
            flags |= KeyModifiers::CONTROL;
        }
        let code = match (parameter, final_char) {
            ("" | "1", 'A') => KeyCode::Up,
            ("" | "1", 'B') => KeyCode::Down,
            ("" | "1", 'C') => KeyCode::Right,
            ("" | "1", 'D') => KeyCode::Left,
            ("" | "1", 'H') | ("1" | "7", '~') => KeyCode::Home,
            ("" | "1", 'F') | ("4" | "8", '~') => KeyCode::End,
            ("2", '~') => KeyCode::Insert,
            ("3", '~') => KeyCode::Delete,
            ("5", '~') => KeyCode::PageUp,
            ("6", '~') => KeyCode::PageDown,
            ("" | "1", 'P') | ("11", '~') => KeyCode::F(1),
            ("" | "1", 'Q') | ("12", '~') => KeyCode::F(2),
            ("" | "1", 'R') | ("13", '~') => KeyCode::F(3),
            ("" | "1", 'S') | ("14", '~') => KeyCode::F(4),
            ("15", '~') => KeyCode::F(5),
            ("17", '~') => KeyCode::F(6),
            ("18", '~') => KeyCode::F(7),
            ("19", '~') => KeyCode::F(8),
            ("20", '~') => KeyCode::F(9),
            ("21", '~') => KeyCode::F(10),
            ("23", '~') => KeyCode::F(11),
            ("24", '~') => KeyCode::F(12),
            ("", 'Z') => {
                flags |= KeyModifiers::SHIFT;
                KeyCode::BackTab
            }
            _ => return None,
        };
        Some(KeyEvent::new(code, flags))
    }
}
