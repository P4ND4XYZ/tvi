use merman::ascii::{
    AsciiColorMode, AsciiError, AsciiGraphPresentation, AsciiLayoutProfile, AsciiOutputEncoding,
    AsciiOutputOutcome, AsciiProjection, AsciiRenderOptions, AsciiViewportPolicy,
    TerminalWidthProfile,
};
use merman::{
    AsciiRequest, CancelReason, OperationCancelled, OperationControl, OperationPhase, RenderError,
    RenderOutput, RenderRequest, Renderer,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TextDiagram {
    pub(crate) rows: Vec<String>,
    /// Natural width in display columns using Merman's default Unicode width profile.
    pub(crate) width: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextFailure {
    NoDiagram,
    Unsupported,
    InvalidDiagram,
    UnsafeOutput,
    Cancelled,
    DeadlineExceeded,
}

impl From<OperationCancelled> for TextFailure {
    fn from(error: OperationCancelled) -> Self {
        match error.reason {
            CancelReason::Requested => Self::Cancelled,
            CancelReason::DeadlineExceeded => Self::DeadlineExceeded,
        }
    }
}

// Keep the production worker's coordination independent of Merman's control type.
// The text path has no presentation or native-font initializer.
#[derive(Clone)]
pub(crate) struct Control(OperationControl);

impl Control {
    pub(crate) fn new() -> Self {
        Self(OperationControl::new())
    }

    pub(crate) fn cancel(&self) {
        self.0.cancel();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    pub(crate) fn child(&self, remaining: std::time::Duration) -> Self {
        Self(self.0.child().with_deadline(remaining))
    }

    /// Render at natural width without preparing a terminal or fonts.
    /// The caller owns the deadline scope (document or diagram) of this control.
    pub(crate) fn text(&self, source: &str) -> Result<TextDiagram, TextFailure> {
        // The upstream parser can classify blank input as a parse failure.
        self.0.checkpoint_at(OperationPhase::Admission)?;
        if source.trim().is_empty() {
            return Err(TextFailure::NoDiagram);
        }
        let request = AsciiRequest {
            options: AsciiRenderOptions::unicode()
                .with_color_mode(AsciiColorMode::Plain)
                .with_terminal_width_profile(TerminalWidthProfile::Unicode)
                .with_layout_profile(AsciiLayoutProfile::Canonical)
                .with_graph_presentation(AsciiGraphPresentation::Strict),
            viewport: AsciiViewportPolicy::unrestricted(),
            ..AsciiRequest::default()
        };
        let rendered =
            Renderer::new().render(RenderRequest::ascii(source, self.0.clone(), request));
        self.0.checkpoint_at(OperationPhase::Emit)?;
        let rendered = rendered.map_err(|error| match error {
            RenderError::Cancelled(error) => error.into(),
            RenderError::NoDiagram => TextFailure::NoDiagram,
            RenderError::Ascii(
                AsciiError::UnsupportedDiagram { .. } | AsciiError::UnsupportedFeature { .. },
            ) => TextFailure::Unsupported,
            _ => TextFailure::InvalidDiagram,
        })?;
        let RenderOutput::Ascii(Some(output)) = rendered else {
            return Err(TextFailure::NoDiagram);
        };
        if output.outcome == AsciiOutputOutcome::Empty || output.emitted_extent.width() == 0 {
            return Err(TextFailure::NoDiagram);
        }
        if output.projection != AsciiProjection::Diagrammatic
            || output.outcome != AsciiOutputOutcome::Primary
        {
            return Err(TextFailure::Unsupported);
        }
        if output.encoding != AsciiOutputEncoding::Plain {
            return Err(TextFailure::UnsafeOutput);
        }
        let mut rows = Vec::with_capacity(output.emitted_extent.height());
        // Split on LF only: an unexpected CR must be rejected rather than stripped.
        for row in output.text.split_terminator('\n') {
            if row.chars().any(char::is_control) {
                return Err(TextFailure::UnsafeOutput);
            }
            rows.push(row.to_owned());
        }
        self.0.checkpoint_at(OperationPhase::Emit)?;
        Ok(TextDiagram {
            rows,
            width: output.emitted_extent.width(),
        })
    }
}
