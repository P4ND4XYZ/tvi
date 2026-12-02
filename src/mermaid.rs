//! Time-bounded, in-process Mermaid text conversion. Session owns scheduling and publication.

mod merman;

use std::time::{Duration, Instant};

#[cfg(test)]
use std::sync::Arc;

pub(crate) use self::merman::{Control, TextDiagram, TextFailure};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub(crate) per_diagram: Duration,
    pub(crate) per_document: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_diagram: Duration::from_secs(10),
            per_document: Duration::from_secs(30),
        }
    }
}

impl Limits {
    pub(crate) fn for_scope(self, scope: TimeoutScope) -> Duration {
        match scope {
            TimeoutScope::Diagram => self.per_diagram,
            TimeoutScope::Document => self.per_document,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimeoutScope {
    Diagram,
    Document,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    Convert(TextFailure),
    Cancelled,
    Timeout(TimeoutScope),
}

impl Failure {
    pub(crate) fn diagnostic(self) -> Option<&'static str> {
        Some(match self {
            Self::Convert(TextFailure::InvalidDiagram) => "invalid_diagram",
            Self::Convert(TextFailure::Unsupported) => "unsupported_diagram",
            Self::Convert(TextFailure::NoDiagram) => "no_diagram",
            Self::Convert(TextFailure::UnsafeOutput) => "unsafe_output",
            _ => return None,
        })
    }
}

pub(crate) struct Conversion {
    pub(crate) result: Result<TextDiagram, Failure>,
    pub(crate) elapsed: Duration,
}

#[cfg(test)]
type TestRender = dyn Fn(&str, &Control) -> Result<TextDiagram, TextFailure> + Send + Sync;

#[derive(Clone, Default)]
pub(crate) struct Mermaid {
    pub(crate) limits: Limits,
    #[cfg(test)]
    render: Option<Arc<TestRender>>,
    #[cfg(test)]
    clock: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
}

impl Mermaid {
    #[cfg(test)]
    pub(crate) fn scripted(
        render: impl Fn(&str, &Control) -> Result<TextDiagram, TextFailure> + Send + Sync + 'static,
    ) -> Self {
        Self {
            render: Some(Arc::new(render)),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_clock(
        mut self,
        limits: Limits,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        self.limits = limits;
        self.clock = Some(Arc::new(clock));
        self
    }

    pub(crate) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            return clock();
        }
        Instant::now()
    }

    pub(crate) fn check(
        &self,
        control: &Control,
        document: Instant,
        diagram: Instant,
        now: Instant,
    ) -> Result<(), Failure> {
        if control.is_cancelled() {
            Err(Failure::Cancelled)
        } else if now.duration_since(document) >= self.limits.per_document {
            Err(Failure::Timeout(TimeoutScope::Document))
        } else if now.duration_since(diagram) >= self.limits.per_diagram {
            Err(Failure::Timeout(TimeoutScope::Diagram))
        } else {
            Ok(())
        }
    }

    pub(crate) fn convert(
        &self,
        control: &Control,
        document: Instant,
        diagram: Instant,
        source: &str,
    ) -> Result<TextDiagram, Failure> {
        let now = self.now();
        self.check(control, document, diagram, now)?;
        let document_remaining = self
            .limits
            .per_document
            .checked_sub(now.duration_since(document))
            .unwrap();
        let diagram_remaining = self
            .limits
            .per_diagram
            .checked_sub(now.duration_since(diagram))
            .unwrap();
        let (remaining, scope) = if document_remaining <= diagram_remaining {
            (document_remaining, TimeoutScope::Document)
        } else {
            (diagram_remaining, TimeoutScope::Diagram)
        };
        let child = control.child(remaining);
        #[cfg(test)]
        if let Some(render) = &self.render {
            return render(source, &child).map_err(|error| conversion_failure(error, scope));
        }
        child
            .text(source)
            .map_err(|error| conversion_failure(error, scope))
    }
}

fn conversion_failure(error: TextFailure, scope: TimeoutScope) -> Failure {
    // Never pass raw renderer errors (which can contain input) to session or logging.
    match error {
        TextFailure::Cancelled => Failure::Cancelled,
        TextFailure::DeadlineExceeded => Failure::Timeout(scope),
        other => Failure::Convert(other),
    }
}
