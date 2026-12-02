use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    markdown::mermaid::Diagram,
    mermaid::{Control, Conversion, Failure, Mermaid, TimeoutScope},
};

use super::Target;

pub(super) struct Request {
    pub target: Target,
    pub renderer: Mermaid,
    pub diagrams: Vec<Diagram>,
    pub started: Arc<OnceLock<Instant>>,
}

pub(in crate::session) struct Updates {
    pub target: Target,
    pub events: Vec<Event>,
}

pub(in crate::session) enum Event {
    Diagram {
        ordinal: usize,
        line: usize,
        conversion: Conversion,
        timeout_limit: Option<Duration>,
    },
    Stopped(Option<io::ErrorKind>),
}

#[derive(Default)]
pub(in crate::session) struct Jobs {
    running: Option<Worker>,
    queued: Option<Request>,
}

struct Worker {
    target: Target,
    control: Control,
    handoff: Arc<Mutex<()>>,
    thread: JoinHandle<()>,
    events: Option<Receiver<Event>>,
}

impl Jobs {
    pub(super) fn queue(&mut self, request: Request) {
        self.queued = Some(request);
    }

    pub(in crate::session) fn cancel(&mut self) {
        drop(self.detach());
    }

    pub(in crate::session) fn cancel_for_history(&mut self) -> Option<Updates> {
        let (target, events) = self.detach()?;
        // No results can enter the queue after detach. Only enqueued outcomes
        // count as complete; a cancellation-induced disconnect does not.
        Some(Updates {
            target,
            events: events.try_iter().collect(),
        })
    }

    fn detach(&mut self) -> Option<(Target, Receiver<Event>)> {
        self.queued = None;
        let worker = self.running.as_mut()?;
        let _handoff = worker
            .handoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        worker.control.cancel();
        Some((worker.target, worker.events.take()?))
    }

    pub(in crate::session) fn poll(&mut self) -> Option<Updates> {
        if self
            .running
            .as_ref()
            .is_some_and(|worker| worker.events.is_none() && worker.thread.is_finished())
            && let Some(worker) = self.running.take()
        {
            drop(worker.thread.join());
        }
        // Keep just the newest request and do not wait for a cancelled worker.
        if self.running.is_none()
            && let Some(request) = self.queued.take()
        {
            let target = request.target;
            match Worker::start(request) {
                Ok(worker) => self.running = Some(worker),
                Err(error) => {
                    return Some(Updates {
                        target,
                        events: vec![Event::Stopped(Some(error.kind()))],
                    });
                }
            }
        }
        let worker = self.running.as_mut()?;
        let receiver = worker.events.as_ref()?;
        let mut events = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    worker.events = None;
                    events.push(Event::Stopped(None));
                    break;
                }
            }
        }
        (!events.is_empty()).then_some(Updates {
            target: worker.target,
            events,
        })
    }
}

impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel();
        if let Some(worker) = self.running.take() {
            // Exit can wait for a synchronous native section; document changes do not.
            drop(worker.thread.join());
        }
    }
}

impl Worker {
    fn start(request: Request) -> io::Result<Self> {
        let (send, events) = mpsc::channel();
        let control = Control::new();
        let job_control = control.clone();
        let handoff = Arc::new(Mutex::new(()));
        let job_handoff = Arc::clone(&handoff);
        let target = request.target;
        let thread = thread::Builder::new()
            .name("tvi-mermaid".into())
            .spawn(move || {
                for diagram in request.diagrams {
                    let started = {
                        let _handoff = job_handoff.lock().unwrap_or_else(PoisonError::into_inner);
                        if job_control.is_cancelled() {
                            break;
                        }
                        request.renderer.now()
                    };
                    let document = *request.started.get_or_init(|| started);
                    let result =
                        request
                            .renderer
                            .convert(&job_control, document, started, &diagram.source);
                    {
                        let _handoff = job_handoff.lock().unwrap_or_else(PoisonError::into_inner);
                        let now = request.renderer.now();
                        // Recheck under the lock immediately before handoff. The UI
                        // can accept an already queued result after its deadline.
                        let result =
                            match request.renderer.check(&job_control, document, started, now) {
                                Ok(()) => result,
                                Err(error) => Err(error),
                            };
                        let timeout_limit = match result {
                            Err(Failure::Cancelled) => break,
                            Err(Failure::Timeout(scope)) => {
                                Some(request.renderer.limits.for_scope(scope))
                            }
                            _ => None,
                        };
                        let stop = matches!(result, Err(Failure::Timeout(TimeoutScope::Document)));
                        let sent = send.send(Event::Diagram {
                            ordinal: diagram.ordinal,
                            line: diagram.line,
                            conversion: Conversion {
                                result,
                                elapsed: now.duration_since(started),
                            },
                            timeout_limit,
                        });
                        if stop || sent.is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            target,
            control,
            handoff,
            thread,
            events: Some(events),
        })
    }
}
