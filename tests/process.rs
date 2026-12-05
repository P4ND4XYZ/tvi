#[allow(
    dead_code,
    reason = "the included runtime API is also used outside this test crate"
)]
#[path = "../src/process.rs"]
mod process;
#[path = "../src/session/tests/process_fixture.rs"]
mod process_fixture;
#[cfg(windows)]
#[allow(
    dead_code,
    reason = "extractor job limits are not part of this fixture"
)]
#[path = "../src/process/windows.rs"]
mod windows_job;

use std::{
    error::Error,
    fs::{self, File},
    io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use process::jobs::{self, Child, Event, RequestError};

fn launch(program: &Path, cwd: &Path, args: &[&str]) -> Result<Child, Box<dyn Error>> {
    let args: Vec<_> = args.iter().map(ToString::to_string).collect();
    Ok(jobs::spawn(
        program.to_str().ok_or("fixture path not UTF-8")?,
        &args,
        Some(cwd),
    )
    .map_err(|error| error.source)?)
}

fn until(mut ready: impl FnMut() -> Result<bool, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if ready()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("process fixture deadline exceeded".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn managed_pipes_are_bidirectional_and_drain_before_exit() -> Result<(), Box<dyn Error>> {
    let work = tempfile::tempdir()?;
    let program = process_fixture::compile(work.path())?;
    fs::write(work.path().join("cwd-marker"), "correct cwd")?;
    let child = launch(&program, work.path(), &["echo", "日本語 a \"quoted\" & |"])?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    until(|| {
        match child.try_event() {
            Some(Event::Stdout(part)) => stdout.extend(part),
            Some(Event::Stderr(part)) => stderr.extend(part),
            Some(_) => return Err("unexpected event before input".into()),
            None => {}
        }
        Ok(stdout == b"ready\0" && stderr == b"separate\0")
    })?;

    assert!(child.write(b"a\0").is_ok());
    assert!(matches!(
        child.write(&vec![0; 1024 * 1024 + 1]),
        Err(RequestError::Full)
    ));
    assert!(child.write(b"bc").is_ok());
    until(|| {
        if let Some(Event::Stdout(part)) = child.try_event() {
            stdout.extend(part);
        }
        Ok(stdout == b"ready\0a\0bc")
    })?;

    // More than the OS pipe's small buffer, followed by a separate queued write.
    let bulk = vec![0x9e; 96 * 1024];
    assert!(child.write(&bulk).is_ok());
    assert!(child.write(b"tail").is_ok());
    child.close_stdin();
    child.close_stdin();
    assert!(matches!(
        child.write(b"not accepted"),
        Err(RequestError::Closed)
    ));
    until(|| {
        match child.try_event() {
            Some(Event::Stdout(part)) => stdout.extend(part),
            Some(Event::Error(kind, error)) => return Err(format!("{kind}: {error}").into()),
            Some(Event::Exit { status, terminated }) => {
                assert_eq!(status.and_then(|status| status.code()), Some(7));
                assert!(!terminated);
                return Ok(true);
            }
            Some(Event::Stderr(part)) => stderr.extend(part),
            None => {}
        }
        Ok(false)
    })?;
    let mut expected = b"ready\0a\0bc".to_vec();
    expected.extend(bulk);
    expected.extend(b"tail");
    assert_eq!(stdout, expected);
    assert_eq!(stderr, b"separate\0");
    assert!(child.try_event().is_none());
    child.terminate();
    child.terminate();
    Ok(())
}

fn ready(cwd: &Path, name: &str) -> Result<bool, Box<dyn Error>> {
    Ok(cwd.join(format!("{name}.ready")).exists())
}

fn released(cwd: &Path, name: &str) -> io::Result<bool> {
    let file = File::open(cwd.join(format!("{name}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

#[test]
fn managed_drop_stops_the_tree_even_with_a_full_stdin_pipe() -> Result<(), Box<dyn Error>> {
    let work = tempfile::tempdir()?;
    let program = process_fixture::compile(work.path())?;
    let child = launch(&program, work.path(), &["tree"])?;
    until(|| ready(work.path(), "descendant"))?;
    assert!(!released(work.path(), "descendant")?);
    assert!(!released(work.path(), "root")?);
    assert!(child.write(&vec![b'w'; 1024 * 1024]).is_ok());
    assert!(matches!(
        child.write(b"not accepted"),
        Err(RequestError::Full)
    ));
    drop(child);
    until(|| Ok(released(work.path(), "root")? && released(work.path(), "descendant")?))
}

#[test]
fn managed_exit_does_not_wait_for_a_descendant_with_inherited_pipes() -> Result<(), Box<dyn Error>>
{
    let work = tempfile::tempdir()?;
    let program = process_fixture::compile(work.path())?;
    let child = launch(&program, work.path(), &["tree-exit"])?;
    until(|| match child.try_event() {
        Some(Event::Exit { status, terminated }) => {
            assert!(status.is_some_and(|status| status.success()));
            assert!(!terminated);
            Ok(true)
        }
        Some(Event::Error(kind, error)) => Err(format!("{kind}: {error}").into()),
        _ => Ok(false),
    })?;
    until(|| Ok(ready(work.path(), "descendant")? && released(work.path(), "descendant")?))
}

#[test]
fn managed_stdin_error_is_distinct_from_exit_and_terminate_is_idempotent()
-> Result<(), Box<dyn Error>> {
    let work = tempfile::tempdir()?;
    let program = process_fixture::compile(work.path())?;
    let child = launch(&program, work.path(), &["close-input"])?;
    until(|| ready(work.path(), "closed-stdin"))?;
    assert!(child.write(b"accepted by the local queue").is_ok());
    until(|| match child.try_event() {
        Some(Event::Error("stdin", _)) => Ok(true),
        Some(_) => Err("expected a stdin error before exit".into()),
        None => Ok(false),
    })?;
    assert!(matches!(
        child.write(b"no more writes"),
        Err(RequestError::Closed)
    ));
    assert!(!released(work.path(), "closed-stdin")?);
    child.terminate();
    child.terminate();
    until(|| match child.try_event() {
        Some(Event::Exit { status, terminated }) => {
            // Closing a Windows job may leave a zero exit code. The
            // explicit termination flag is independent of the OS code.
            assert!(status.is_some(), "managed root was not reaped");
            assert!(terminated);
            Ok(true)
        }
        Some(_) => Err("expected only the exit event after termination".into()),
        None => Ok(false),
    })?;
    assert!(released(work.path(), "closed-stdin")?);
    Ok(())
}
