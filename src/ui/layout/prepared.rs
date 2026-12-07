use std::{borrow::Cow, ops::Deref, sync::Arc};

use image::DynamicImage;
use ratatui::text::{Line, Span, Text};

use crate::{app::vcs_diff::Snapshot, markdown::RenderedMarkdown, terminal::ImageMode};

use super::Layout;

pub(super) enum Source<'a> {
    Borrowed(&'a RenderedMarkdown),
    Shared(Arc<RenderedMarkdown>),
}

impl Deref for Source<'_> {
    type Target = RenderedMarkdown;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Borrowed(document) => document,
            Self::Shared(document) => document,
        }
    }
}

impl Layout<'static> {
    pub(crate) fn prepare(
        document: &Arc<RenderedMarkdown>,
        comparison: Option<&Snapshot>,
        width: u16,
        images: &[Option<Arc<DynamicImage>>],
        mode: ImageMode,
    ) -> Self {
        if let Some(comparison) = comparison {
            Layout::with_shared_comparison(comparison, document, width, images, mode)
                .into_prepared(document.clone(), Some(comparison.base.clone()))
        } else {
            Layout::with_shared_images(document, width, images, mode)
                .into_prepared(document.clone(), None)
        }
    }
}

impl Layout<'_> {
    /// Transfer rendered lines out of the worker without borrowing its local
    /// data. Owned spans and all row/index/image buffers move as-is.
    pub(super) fn into_prepared(
        self,
        document: Arc<RenderedMarkdown>,
        base: Option<Arc<RenderedMarkdown>>,
    ) -> Layout<'static> {
        let text = Text::from(
            self.text
                .lines
                .into_iter()
                .map(|line| Line {
                    style: line.style,
                    alignment: line.alignment,
                    spans: line
                        .spans
                        .into_iter()
                        .map(|span| Span {
                            style: span.style,
                            content: Cow::Owned(span.content.into_owned()),
                        })
                        .collect(),
                })
                .collect::<Vec<_>>(),
        )
        .style(self.text.style);
        Layout {
            text,
            document: Some(Source::Shared(document)),
            raw: self.raw,
            rows: self.rows,
            #[cfg(test)]
            search_len: self.search_len,
            reflowed: self.reflowed,
            cursor: self.cursor,
            logical_rows: self.logical_rows,
            images: self.images,
            pdf_raster: self.pdf_raster,
            comparison: self
                .comparison
                .zip(base)
                .map(|(left, document)| Box::new(left.into_prepared(document))),
        }
    }
}
