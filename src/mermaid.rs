//! Time-bounded, in-process Mermaid conversion. Scheduling and publication belong to session.

mod cache;
mod merman;

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use image::DynamicImage;

use self::merman::ErrorKind;
pub(crate) use self::merman::{Control, MermanRenderer, RasterLimits};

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
    Font,
    InvalidDiagram,
    NoDiagram,
    InvalidSvg,
    NoCachedSvg,
    RasterBudget,
    RasterAllocation,
    Cancelled,
    Timeout(TimeoutScope),
}

impl Failure {
    pub(crate) fn diagnostic(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::Font => ("font", "font_unavailable"),
            Self::InvalidDiagram => ("convert", "invalid_or_unsupported_diagram"),
            Self::NoDiagram => ("convert", "no_diagram"),
            Self::InvalidSvg => ("rasterize", "invalid_svg"),
            Self::RasterBudget => ("rasterize", "image_size_or_budget"),
            Self::RasterAllocation => ("rasterize", "allocation_failed"),
            Self::NoCachedSvg | Self::Cancelled | Self::Timeout(_) => return None,
        })
    }
}

impl From<ErrorKind> for Failure {
    fn from(error: ErrorKind) -> Self {
        // Do not pass raw renderer errors (which can contain input) to session or logging.
        match error {
            ErrorKind::Cancelled(_) => Self::Cancelled,
            ErrorKind::Font(_) => Self::Font,
            ErrorKind::Mermaid(_) => Self::InvalidDiagram,
            ErrorKind::NoDiagram => Self::NoDiagram,
            ErrorKind::InvalidSvg(_) => Self::InvalidSvg,
            ErrorKind::NoRasterBudget => Self::RasterBudget,
            ErrorKind::RasterAllocation => Self::RasterAllocation,
        }
    }
}

pub(crate) struct Conversion {
    pub(crate) result: Result<DynamicImage, Failure>,
    pub(crate) elapsed: Duration,
    pub(crate) cache_hit: bool,
}

#[cfg(test)]
type TestRender =
    dyn Fn(&str, RasterLimits, &Control) -> Result<DynamicImage, Failure> + Send + Sync;

/// Cheap configuration only. The worker owns and initializes native rendering resources.
#[derive(Clone, Default)]
pub(crate) struct Mermaid {
    pub(crate) limits: Limits,
    #[cfg(test)]
    render: Option<Arc<TestRender>>,
    #[cfg(test)]
    clock: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    #[cfg(test)]
    cache_root: Option<std::path::PathBuf>,
}

impl Mermaid {
    #[cfg(test)]
    pub(crate) fn scripted(
        render: impl Fn(&str, RasterLimits, &Control) -> Result<DynamicImage, Failure>
        + Send
        + Sync
        + 'static,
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

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            return clock();
        }
        Instant::now()
    }

    #[cfg(test)]
    pub(crate) fn with_cache(mut self, root: std::path::PathBuf) -> Self {
        self.cache_root = Some(root);
        self
    }

    pub(crate) fn start_document(
        self,
        started: Arc<OnceLock<Instant>>,
        control: Control,
        renderer: Option<MermanRenderer>,
    ) -> Document {
        #[cfg(test)]
        let cache = self.cache_root.clone().map(cache::Cache::new);
        #[cfg(not(test))]
        let cache = cache::Cache::from_env();
        Document {
            options: self,
            started,
            control,
            renderer,
            cache,
        }
    }
}

pub(crate) struct Document {
    options: Mermaid,
    started: Arc<OnceLock<Instant>>,
    control: Control,
    renderer: Option<MermanRenderer>,
    cache: Option<cache::Cache>,
}

pub(crate) struct Attempt {
    document: Instant,
    diagram: Instant,
}

impl Document {
    pub(crate) fn prepare(&mut self) -> Result<(), Failure> {
        #[cfg(test)]
        if self.options.render.is_some() {
            return Ok(());
        }
        if self.renderer.is_none() {
            // Discover system fonts before admitting the first diagram, without
            // consuming either conversion deadline during initial preparation.
            let prepare_control = if let Some(started) = self.started.get() {
                let elapsed = self.options.now().duration_since(*started);
                let remaining = self.options.limits.per_document.saturating_sub(elapsed);
                if remaining.is_zero() {
                    return Ok(());
                }
                self.control.child(remaining)
            } else {
                self.control.clone()
            };
            self.renderer = Some(prepare_control.initialize()?);
        }
        Ok(())
    }

    pub(crate) fn into_renderer(self) -> Option<MermanRenderer> {
        self.renderer
    }

    pub(crate) fn begin(&self) -> Attempt {
        let diagram = self.options.now();
        let document = *self.started.get_or_init(|| diagram);
        // The initial batch's shared start time survives viewport requests.
        Attempt { document, diagram }
    }

    fn check(&self, attempt: &Attempt, now: Instant) -> Result<(), Failure> {
        let limits = self.options.limits;
        // Merman's stopping reason is sticky and doesn't name the expired scope.
        if self.control.is_cancelled() {
            Err(Failure::Cancelled)
        } else if now.duration_since(attempt.document) >= limits.per_document {
            Err(Failure::Timeout(TimeoutScope::Document))
        } else if now.duration_since(attempt.diagram) >= limits.per_diagram {
            Err(Failure::Timeout(TimeoutScope::Diagram))
        } else {
            Ok(())
        }
    }

    pub(crate) fn convert(
        &self,
        attempt: &Attempt,
        source: &str,
        limits: RasterLimits,
        cache_only: bool,
    ) -> Result<(DynamicImage, bool), Failure> {
        let now = self.options.now();
        self.check(attempt, now)?;
        if limits.remaining_rgba_bytes < 4 {
            return Err(Failure::RasterBudget);
        }
        let deadlines = self.options.limits;
        let control = self.control.child(
            deadlines
                .per_diagram
                .checked_sub(now.duration_since(attempt.diagram))
                .unwrap()
                .min(
                    deadlines
                        .per_document
                        .checked_sub(now.duration_since(attempt.document))
                        .unwrap(),
                ),
        );
        #[cfg(test)]
        if let Some(render) = &self.options.render {
            return if cache_only {
                Err(Failure::NoCachedSvg)
            } else {
                render(source, limits, &control).map(|image| (image, false))
            };
        }
        let renderer = self
            .renderer
            .as_ref()
            .expect("renderer prepared before conversion");
        let check = || self.check(attempt, self.options.now());
        let key = self
            .cache
            .as_ref()
            .map(|_| cache::key(merman::SVG_RECIPE, source));
        if let Some((cache, key)) = self.cache.as_ref().zip(key.as_deref()) {
            let action = if cache_only {
                "show_code"
            } else {
                "regenerate"
            };
            let entry = cache.lookup(key);
            check()?;
            match entry {
                Ok(Some(svg)) => {
                    let raster = control.rasterize(renderer, &svg, limits);
                    check()?;
                    match raster {
                        Ok(image) => return Ok((image, true)),
                        Err(ErrorKind::InvalidSvg(_)) => {
                            cache::Issue::InvalidSvg.log("validate", action);
                        }
                        // A font, raster budget, or allocation error says nothing
                        // about the validity of this cached SVG.
                        Err(other) => return Err(other.into()),
                    }
                }
                Ok(None) => {}
                Err(issue) => issue.log("read", action),
            }
        }
        if cache_only {
            return Err(Failure::NoCachedSvg);
        }
        check()?;
        let svg = control.svg(renderer, source)?;
        check()?;
        let image = control.rasterize(renderer, &svg, limits)?;
        check()?;
        if let Some((cache, key)) = self.cache.as_ref().zip(key.as_deref())
            && let Err(issue) = cache.save(key, &svg, || check().is_ok())
        {
            issue.log("save", "display_without_cache");
        }
        Ok((image, false))
    }

    // Called under the handoff lock, immediately before publication. Queued results
    // stay valid after their deadline if the conversion and handoff finished in time.
    pub(crate) fn finish(
        &self,
        attempt: &Attempt,
        result: &mut Result<(DynamicImage, bool), Failure>,
    ) -> (Duration, Option<(DynamicImage, bool)>) {
        let now = self.options.now();
        let rejected = self
            .check(attempt, now)
            .err()
            .and_then(|failure| std::mem::replace(result, Err(failure)).ok());
        // The rejected image can be freed outside the handoff lock.
        (now.duration_since(attempt.diagram), rejected)
    }
}
