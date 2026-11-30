//! Managed children; only bounded queues and nonblocking polls reach Lua.
use std::{
    collections::VecDeque,
    env,
    io::{self, Write},
    path::Path,
    process::{ChildStderr, ChildStdin, ChildStdout, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use super::{RunError, command, spawn_error};

#[cfg(unix)]
#[path = "unix.rs"]
mod platform;
#[cfg(windows)]
use crate::windows_job::managed as platform;

const TICK: Duration = Duration::from_millis(5);
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const MAX_INPUT_CHUNKS: usize = 32;
const OUTPUT_EVENTS: usize = 32;
const READ_SIZE: usize = 8192;
// Normally only the bytes in the OS pipe at direct-child exit remain. This
// also limits drain from an unmanaged writer that escaped the process group.
const DRAIN_LIMIT: usize = 4 * 1024 * 1024;

pub enum Event {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Error(&'static str, io::Error),
    Exit {
        status: Option<ExitStatus>,
        terminated: bool,
    },
}

#[derive(Debug)]
pub enum RequestError {
    Closed,
    Full,
}

impl RequestError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Closed => "stdin is closed",
            Self::Full => "stdin queue is full",
        }
    }
}

pub struct Child {
    input: Arc<Input>,
    receiver: Option<Receiver<Event>>,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Input {
    state: Mutex<InputState>,
    ready: Condvar,
    terminated: AtomicBool,
    abandoned: AtomicBool,
}

#[derive(Default)]
struct InputState {
    items: VecDeque<Vec<u8>>,
    // Include the in-flight write in both limits.
    bytes: usize,
    chunks: usize,
    closing: bool,
    stopped: bool,
}

impl Input {
    fn lock(&self) -> MutexGuard<'_, InputState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn stop(&self) {
        let mut state = self.lock();
        state.stopped = true;
        state.items.clear();
        self.ready.notify_one();
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut state = self.lock();
        loop {
            if state.stopped {
                return None;
            }
            if let Some(data) = state.items.pop_front() {
                return Some(data);
            }
            if state.closing {
                return None;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Child {
    pub fn write(&self, data: &[u8]) -> Result<(), RequestError> {
        let mut state = self.input.lock();
        if state.closing || state.stopped {
            return Err(RequestError::Closed);
        }
        if data.is_empty() {
            return Ok(());
        }
        if data.len() > MAX_INPUT_BYTES - state.bytes || state.chunks == MAX_INPUT_CHUNKS {
            return Err(RequestError::Full);
        }
        state.items.push_back(data.to_vec());
        state.bytes += data.len();
        state.chunks += 1;
        self.input.ready.notify_one();
        Ok(())
    }

    pub fn close_stdin(&self) {
        self.input.lock().closing = true;
        self.input.ready.notify_one();
    }

    pub fn terminate(&self) {
        self.input.terminated.store(true, Ordering::Release);
        self.input.stop();
    }

    pub fn try_event(&self) -> Option<Event> {
        self.receiver.as_ref()?.try_recv().ok()
    }

    pub fn detach_finished(mut self) {
        // Exit is sent only after process, pipes and writer are cleaned up.
        // Do not join on the UI thread when the callback is being delivered.
        drop(self.worker.take());
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.input.abandoned.store(true, Ordering::Release);
            self.terminate();
            drop(self.receiver.take());
            drop(worker.join());
        }
    }
}

pub fn spawn(program: &str, args: &[String], cwd: Option<&Path>) -> Result<Child, RunError> {
    let path = env::var_os("PATH");
    let mut command = command(program, args, cwd, path.as_deref())?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut running = platform::Running::spawn(&mut command).map_err(spawn_error)?;
    let missing = || spawn_error(io::Error::other("cannot create child pipes"));
    let stdin = running.child.stdin.take().ok_or_else(missing)?;
    let stdout = running.child.stdout.take().ok_or_else(missing)?;
    let stderr = running.child.stderr.take().ok_or_else(missing)?;
    #[cfg(unix)]
    platform::prepare(&stdin, &stdout, &stderr).map_err(spawn_error)?;
    let input = Arc::new(Input::default());
    let writing = Arc::clone(&input);
    let (sender, receiver) = mpsc::sync_channel(OUTPUT_EVENTS);
    let worker = thread::Builder::new()
        .name("tvi-child".into())
        .spawn(move || supervise(running, stdin, stdout, stderr, &writing, &sender))
        .map_err(spawn_error)?;
    Ok(Child {
        input,
        receiver: Some(receiver),
        worker: Some(worker),
    })
}

fn write_stdin(mut pipe: ChildStdin, input: &Input) -> io::Result<()> {
    while let Some(data) = input.take() {
        let mut remaining = data.as_slice();
        while !remaining.is_empty() {
            if input.lock().stopped {
                return Ok(());
            }
            match pipe.write(remaining) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                Ok(count) => remaining = &remaining[count..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(TICK),
                Err(_) if input.lock().stopped => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        let mut state = input.lock();
        state.bytes -= data.len();
        state.chunks -= 1;
    }
    if !input.lock().stopped {
        pipe.flush()?;
    }
    Ok(())
}

fn start_writer(stdin: ChildStdin, input: &Arc<Input>) -> io::Result<JoinHandle<io::Result<()>>> {
    let input = Arc::clone(input);
    thread::Builder::new()
        .name("tvi-child-stdin".into())
        .spawn(move || {
            let result = write_stdin(stdin, &input);
            input.stop();
            result
        })
}

fn poll_output(
    pipe: &mut Option<impl platform::ReadPipe>,
    budget: &mut Option<usize>,
    kind: &'static str,
    bytes_event: impl FnOnce(Vec<u8>) -> Event,
) -> Option<Event> {
    let reader = pipe.as_mut()?;
    let mut bytes = [0u8; READ_SIZE];
    match reader.read_available(&mut bytes) {
        Ok(0) => *pipe = None,
        Ok(count) => {
            if let Some(left) = budget {
                if count > *left {
                    *pipe = None;
                    return Some(Event::Error(
                        kind,
                        io::Error::other("pipe drain limit exceeded"),
                    ));
                }
                *left -= count;
            }
            return Some(bytes_event(bytes[..count].to_vec()));
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            // No direct-child writes can arrive after its exit was observed.
            if budget.is_some() {
                *pipe = None;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
        Err(error) => {
            *pipe = None;
            return Some(Event::Error(kind, error));
        }
    }
    None
}

fn supervise(
    mut running: platform::Running,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr: ChildStderr,
    input: &Arc<Input>,
    sender: &SyncSender<Event>,
) {
    let mut pending = VecDeque::new();
    let mut writer = match start_writer(stdin, input) {
        Ok(thread) => Some(thread),
        Err(error) => {
            pending.push_back(Event::Error("stdin", error));
            input.stop();
            running.stop_tree();
            None
        }
    };
    let (mut stdout, mut stderr) = (Some(stdout), Some(stderr));
    let (mut stdout_drain, mut stderr_drain) = (None, None);
    let mut status = None;
    let mut termination_sent = false;
    let mut stderr_first = false;
    loop {
        if input.abandoned.load(Ordering::Acquire) {
            running.stop_tree();
            break;
        }
        if input.terminated.load(Ordering::Acquire) && status.is_none() && !termination_sent {
            running.stop_tree();
            termination_sent = true;
        }
        if status.is_none() {
            match running.poll_exit() {
                Ok(Some(exited)) => status = Some(Some(exited)),
                Ok(None) => {}
                Err(error) => {
                    pending.push_back(Event::Error("wait", error));
                    running.stop_tree();
                    status = Some(running.reap().ok());
                }
            }
            if status.is_some() {
                input.stop();
                stdout_drain = Some(DRAIN_LIMIT);
                stderr_drain = Some(DRAIN_LIMIT);
            }
        }
        if let Some(thread) = writer.as_ref() {
            if status.is_some() || termination_sent {
                platform::cancel_write(thread);
            }
            if thread.is_finished()
                && let Some(thread) = writer.take()
            {
                let result = thread
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("stdin worker failed")));
                if let Err(error) = result {
                    pending.push_back(Event::Error("stdin", error));
                }
            }
        }
        if pending.is_empty() {
            let mut read_stdout =
                || poll_output(&mut stdout, &mut stdout_drain, "stdout", Event::Stdout);
            let mut read_stderr =
                || poll_output(&mut stderr, &mut stderr_drain, "stderr", Event::Stderr);
            let chunk = if stderr_first {
                read_stderr().or_else(read_stdout)
            } else {
                read_stdout().or_else(read_stderr)
            };
            stderr_first = !stderr_first;
            pending.extend(chunk);
        }
        if let Some(event) = pending.pop_front() {
            match sender.try_send(event) {
                Ok(()) => continue,
                Err(TrySendError::Full(event)) => pending.push_front(event),
                Err(TrySendError::Disconnected(_)) => break,
            }
        } else if let Some(status) = status
            && stdout.is_none()
            && stderr.is_none()
            && writer.is_none()
        {
            // All prior messages are already enqueued and the child reaped.
            drop(running);
            drop(sender.send(Event::Exit {
                status,
                terminated: termination_sent,
            }));
            return;
        }
        thread::sleep(TICK);
    }
    input.stop();
    drop(running);
    if let Some(thread) = writer {
        while !thread.is_finished() {
            platform::cancel_write(&thread);
            thread::sleep(TICK);
        }
        drop(thread.join());
    }
}
