//! Local std-only subprocess fixture. The tests compile it with the existing Rust toolchain.

#[cfg(test)]
pub fn compile(directory: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    use std::{
        env, io,
        path::Path,
        process::{Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    let executable = directory.join(if cfg!(windows) {
        "fake-pi.exe"
    } else {
        "fake-pi"
    });
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fake_pi.rs");
    let mut child = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition=2024", "--crate-name=fake_pi"])
        .arg(source)
        .arg("-o")
        .arg(&executable)
        .current_dir(directory)
        .stdin(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(executable),
            Ok(Some(status)) => {
                return Err(io::Error::other(format!("fixture compiler: {status}")));
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            result => {
                drop(child.kill());
                drop(child.wait());
                return Err(result
                    .err()
                    .unwrap_or_else(|| io::Error::other("fixture compile timed out")));
            }
        }
    }
}

#[cfg(not(test))]
fn main() -> std::io::Result<()> {
    use std::{
        env,
        fs::{self, File, OpenOptions},
        io::{self, BufRead, Read, Write},
        path::Path,
        process::{self, Command},
        thread,
        time::{Duration, Instant},
    };

    // Bound even a broken test's escaped children; only this fixture exits.
    thread::spawn(|| {
        thread::sleep(Duration::from_secs(12));
        process::exit(124);
    });
    let args: Vec<_> = env::args().skip(1).collect();
    let hold = |name: &str| -> io::Result<File> {
        let lock = File::create(format!("{name}.lock"))?;
        lock.lock()?;
        fs::write(format!("{name}.ready"), "")?;
        Ok(lock)
    };
    let gate = |path: &str| -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(9);
        while !Path::new(path).exists() {
            if Instant::now() >= deadline {
                return Err(io::Error::other("release did not arrive"));
            }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    };
    if args == ["descendant"] {
        let _lock = hold("descendant")?;
        return gate("descendant.release");
    }
    if args == ["close-input"] {
        close_inherited_stdin()?;
        let _lock = hold("closed-stdin")?;
        return gate("closed-stdin.release");
    }
    if args == ["tree"] || args == ["tree-exit"] {
        let _lock = hold("root")?;
        let _descendant = Command::new(env::current_exe()?)
            .arg("descendant")
            .spawn()?;
        gate("descendant.ready")?;
        if args == ["tree"] {
            gate("root.release")?;
        }
        return Ok(());
    }
    if args == ["echo", "日本語 a \"quoted\" & |"] {
        assert_eq!(fs::read_to_string("cwd-marker")?, "correct cwd");
        let mut out = io::stdout().lock();
        let mut errors = io::stderr().lock();
        let mut input = io::stdin().lock();
        out.write_all(b"ready\0")?;
        out.flush()?;
        errors.write_all(b"separate\0")?;
        errors.flush()?;
        let mut interactive = [0; 4];
        input.read_exact(&mut interactive)?;
        out.write_all(&interactive)?;
        out.flush()?;
        let mut remaining = Vec::new();
        input.read_to_end(&mut remaining)?;
        out.write_all(&remaining)?;
        out.flush()?;
        process::exit(7);
    }
    assert_eq!(args, ["--mode", "rpc", "--no-session"]);
    let mut out = io::stdout().lock();
    let _lock = hold("rpc")?;
    let mut received = OpenOptions::new()
        .create(true)
        .append(true)
        .open("requests.jsonl")?;
    let mut prompts = 0;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let id = line
            .split_once("\"id\":\"")
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(id, _)| id)
            .ok_or_else(|| io::Error::other("missing request id"))?;
        if line.contains("\"type\":\"get_state\"") {
            writeln!(
                out,
                "{{\"id\":\"{id}\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"isStreaming\":false,\"isCompacting\":false}}}}"
            )?;
            out.flush()?;
            continue;
        }
        writeln!(received, "{line}")?;
        prompts += 1;
        if prompts == 1 {
            // An independent extension run settles before this prompt is accepted.
            out.write_all(b"{\"type\":\"agent_settled\",\"aborted\":true}\n")?;
            writeln!(
                out,
                "{{\"id\":\"{id}\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{{\"disposition\":\"started\"}}}}"
            )?;
            out.flush()?;
            gate("release-first")?;
            let record = "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"text\":\"日\",\"stopReason\":\"stop\"}}\r\n";
            let split = record
                .find('日')
                .ok_or_else(|| io::Error::other("missing marker"))?
                + 1;
            out.write_all(&record.as_bytes()[..split])?;
            out.flush()?;
            out.write_all(&record.as_bytes()[split..])?;
            out.write_all(b"{\"type\":\"agent_settled\",\"aborted\":false}\n")?;
        } else {
            writeln!(
                out,
                "{{\"id\":\"{id}\",\"type\":\"response\",\"command\":\"prompt\",\"success\":true,\"data\":{{\"disposition\":\"handled\"}}}}"
            )?;
        }
        out.flush()?;
    }
    Ok(())
}

#[cfg(all(not(test), unix))]
fn close_inherited_stdin() -> std::io::Result<()> {
    unsafe extern "C" {
        fn close(fd: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: this standalone fixture owns its inherited stdin and never reads it in this mode.
    if unsafe { close(0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(all(not(test), windows))]
fn close_inherited_stdin() -> std::io::Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    const STD_INPUT_HANDLE: u32 = u32::MAX - 9;
    // SAFETY: this standalone fixture owns its inherited stdin and never reads it in this mode.
    if unsafe { CloseHandle(GetStdHandle(STD_INPUT_HANDLE)) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
