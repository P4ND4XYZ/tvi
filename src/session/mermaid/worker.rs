use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    images::Budget,
    markdown::mermaid::Diagram,
    mermaid::{Control, Conversion, Failure, MermanRenderer, TimeoutScope},
};

use super::{Mermaid, Target};

pub(super) struct Request {
    pub target: Target,
    pub renderer: Mermaid,
    pub initial: Vec<(Diagram, Kind)>,
    pub replacements: Vec<Diagram>,
    pub budget: Budget,
    pub started: Arc<OnceLock<Instant>>,
}

pub(in crate::session) struct Updates {
    pub target: Target,
    pub events: Vec<Event>,
    pub(super) released: Arc<AtomicUsize>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::session) enum Kind {
    Initial,
    Restore,
    Replace,
}

pub(in crate::session) enum Event {
    Diagram {
        kind: Kind,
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
    renderer: Option<MermanRenderer>,
}

struct Worker {
    target: Target,
    control: Control,
    handoff: Arc<Mutex<()>>,
    thread: JoinHandle<Option<MermanRenderer>>,
    events: Option<Receiver<Event>>,
    released: Arc<AtomicUsize>,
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
        let released = Arc::clone(&self.running.as_ref()?.released);
        // No results can enter the queue after detach. Only enqueued diagram
        // outcomes count as complete; a cancellation-induced disconnect does not.
        Some(Updates {
            target,
            events: events.try_iter().collect(),
            released,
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

    #[cfg(test)]
    pub(super) fn finished_with_receiver(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|worker| worker.events.is_some() && worker.thread.is_finished())
    }

    pub(in crate::session) fn poll(&mut self) -> Option<Updates> {
        if self
            .running
            .as_ref()
            .is_some_and(|worker| worker.events.is_none() && worker.thread.is_finished())
            && let Some(worker) = self.running.take()
        {
            self.renderer = worker.thread.join().ok().flatten();
        }
        // A cancelled synchronous rasterizer may still be unwinding. Keep just
        // the newest request, and never wait for the worker on the UI thread.
        if self.running.is_none()
            && let Some(request) = self.queued.take()
        {
            let target = request.target;
            match Worker::start(request, self.renderer.take()) {
                Ok(worker) => self.running = Some(worker),
                Err(error) => {
                    return Some(Updates {
                        target,
                        events: vec![Event::Stopped(Some(error.kind()))],
                        released: Arc::default(),
                    });
                }
            }
        }
        let worker = self.running.as_mut()?;
        let events = worker.events.as_ref()?;
        let mut output = Vec::new();
        loop {
            match events.try_recv() {
                Ok(event) => output.push(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    worker.events = None;
                    output.push(Event::Stopped(None));
                    break;
                }
            }
        }
        (!output.is_empty()).then_some(Updates {
            target: worker.target,
            events: output,
            released: Arc::clone(&worker.released),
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
    fn start(mut request: Request, mut renderer: Option<MermanRenderer>) -> io::Result<Self> {
        let (send, events) = mpsc::channel();
        let control = Control::new();
        let job_control = control.clone();
        let handoff = Arc::new(Mutex::new(()));
        let job_handoff = Arc::clone(&handoff);
        let released = Arc::new(AtomicUsize::new(0));
        let job_released = Arc::clone(&released);
        let target = request.target;
        let thread = thread::Builder::new()
            .name("tvi-mermaid".into())
            .spawn(move || {
                let limits = request.renderer.limits;
                let phases = [
                    (request.initial, request.started),
                    (
                        request
                            .replacements
                            .into_iter()
                            .map(|diagram| (diagram, Kind::Replace))
                            .collect(),
                        Arc::default(),
                    ),
                ];
                // A resize has its own deadline, without extending the initial
                // deadline or jumping ahead of unpresented diagrams.
                for (diagrams, started) in phases {
                    if diagrams.is_empty() || job_control.is_cancelled() {
                        continue;
                    }
                    let mut document = request.renderer.clone().start_document(
                        started,
                        job_control.clone(),
                        renderer.take(),
                    );
                    let prep = if request.budget.remaining_rgba_bytes() >= 4 {
                        document.prepare()
                    } else {
                        Ok(())
                    };
                    for (diagram, kind) in diagrams {
                        // Old pixels cannot be borrowed against. Only the UI can
                        // credit bytes back after it has actually swapped the slot.
                        request
                            .budget
                            .release(job_released.swap(0, Ordering::Acquire));
                        let attempt = {
                            let _handoff =
                                job_handoff.lock().unwrap_or_else(PoisonError::into_inner);
                            if job_control.is_cancelled() {
                                break;
                            }
                            document.begin()
                        };
                        let mut result = prep.and_then(|()| {
                            document.convert(
                                &attempt,
                                &diagram.source,
                                target.viewport.limits(request.budget),
                                kind == Kind::Restore,
                            )
                        });
                        let (_rejected, stop) = {
                            let _handoff =
                                job_handoff.lock().unwrap_or_else(PoisonError::into_inner);
                            let (elapsed, rejected) = document.finish(&attempt, &mut result);
                            let timeout_limit = match result {
                                Err(Failure::Cancelled) => break,
                                Err(Failure::Timeout(scope)) => Some(limits.for_scope(scope)),
                                _ => None,
                            };
                            let stop =
                                matches!(result, Err(Failure::Timeout(TimeoutScope::Document)));
                            if let Ok((image, _)) = &result {
                                request.budget.charge(image);
                            }
                            let cache_hit = matches!(&result, Ok((_, true)));
                            let sent = send.send(Event::Diagram {
                                kind,
                                ordinal: diagram.ordinal,
                                line: diagram.line,
                                conversion: Conversion {
                                    result: result.map(|(image, _)| image),
                                    elapsed,
                                    cache_hit,
                                },
                                timeout_limit,
                            });
                            (rejected, stop || sent.is_err())
                        };
                        if stop {
                            break;
                        }
                    }
                    renderer = document.into_renderer();
                }
                renderer
            })?;
        Ok(Self {
            target,
            control,
            handoff,
            thread,
            events: Some(events),
            released,
        })
    }
}
