#[path = "../src/mermaid/merman.rs"]
mod adapter;

use std::{error::Error, time::Duration};

use adapter::{ErrorKind, MermanRenderer, RasterLimits};
use merman::{CancelReason, OperationControl, OperationPhase};

const LIMITS: RasterLimits = RasterLimits {
    max_width: 1024,
    max_height: 1024,
    max_pixels: 1024 * 1024,
    remaining_rgba_bytes: 4 * 1024 * 1024,
};
const FLOWCHART: &str = "flowchart TD\nA[開始] --> B[完了]";
const RECT: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40">
    <rect width="80" height="40" fill="#ff5500"/>
</svg>"##;

#[test]
fn renders_four_diagram_families_with_japanese_labels() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    for (family, source, label) in [
        ("flowchart", FLOWCHART, "開始"),
        (
            "sequence",
            "sequenceDiagram\nparticipant A as 利用者\nparticipant B as サーバー\nA->>B: 要求",
            "要求",
        ),
        (
            "ER",
            "erDiagram\nCUSTOMER ||--o{ ORDER : \"購入\"\nCUSTOMER[\"顧客\"]\nORDER[\"注文\"]",
            "顧客",
        ),
        (
            "class",
            "classDiagram\nclass A[\"利用者\"]\nclass B[\"注文\"]\nA --> B",
            "利用者",
        ),
    ] {
        let svg = renderer
            .render_svg(source, &control)
            .map_err(|error| format!("{family} SVG: {error}"))?;
        assert!(svg.contains(label), "{family} lost its label");
        assert!(!svg.contains("<foreignObject"), "{family} has HTML labels");
        let image = renderer
            .rasterize_svg(&svg, LIMITS, &control)
            .map_err(|error| format!("{family} rasterization: {error}"))?;
        assert!(
            image.to_rgba8().pixels().any(|pixel| pixel.0 != [255; 4]),
            "{family} rendered a blank white image"
        );
    }
    Ok(())
}

#[test]
fn renders_pie_state_and_gantt_diagrams() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    for (family, source, label) in [
        (
            "pie",
            "pie title Distribution\n    \"Apples\" : 2\n    \"Oranges\" : 1",
            "Apples",
        ),
        (
            "state",
            "stateDiagram-v2\n    [*] --> Idle\n    Idle --> Active: Start",
            "Start",
        ),
        (
            "gantt",
            "gantt\n    dateFormat YYYY-MM-DD\n    todayMarker off\n    section Planning\n    Design : design, 2025-02-01, 2025-02-04",
            "Design",
        ),
    ] {
        let svg = renderer
            .render_svg(source, &control)
            .map_err(|error| format!("{family} SVG: {error}"))?;
        assert!(svg.contains(label), "{family} lost its label");
        let image = renderer
            .rasterize_svg(&svg, LIMITS, &control)
            .map_err(|error| format!("{family} rasterization: {error}"))?;
        assert!(
            image.into_rgba8().pixels().any(|pixel| pixel.0 != [255; 4]),
            "{family} rendered a blank white image"
        );
    }
    Ok(())
}

#[test]
fn rejects_empty_and_malformed_diagrams() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    assert!(renderer.render_svg("", &control).is_err());
    assert!(renderer.render_svg("flowchart TD\nA[", &control).is_err());
    Ok(())
}

#[test]
fn uses_the_fixed_theme_despite_source_theme_overrides() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    let normal = renderer.render_svg(FLOWCHART, &control)?;
    let overridden = renderer.render_svg(
        &format!("---\nconfig:\n  theme: dark\n  themeVariables:\n    primaryColor: '#123456'\n---\n{FLOWCHART}"),
        &control,
    )?;
    let normal = renderer
        .rasterize_svg(&normal, LIMITS, &control)?
        .into_rgba8();
    let overridden = renderer
        .rasterize_svg(&overridden, LIMITS, &control)?
        .into_rgba8();
    assert!(
        normal == overridden,
        "source theme overrides changed the raster"
    );
    Ok(())
}

#[test]
fn rasterizes_svg_on_an_opaque_white_background() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">
        <rect width="2" height="2" fill="#ff0000" fill-opacity="0.5"/>
    </svg>"##;
    let image = renderer.rasterize_svg(svg, LIMITS, &control)?.into_rgba8();
    assert_eq!(image.dimensions(), (4, 2));
    assert_eq!(image.get_pixel(3, 0).0, [255, 255, 255, 255]);
    assert_eq!(image.get_pixel(0, 0).0, [255, 127, 127, 255]);
    Ok(())
}

#[test]
fn rasterization_preserves_aspect_ratio_and_applies_each_limit() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    for (limits, expected) in [
        (LIMITS, (80, 40)),
        (
            RasterLimits {
                max_width: 40,
                ..LIMITS
            },
            (40, 20),
        ),
        (
            RasterLimits {
                max_height: 10,
                ..LIMITS
            },
            (20, 10),
        ),
        (
            RasterLimits {
                max_pixels: 200,
                ..LIMITS
            },
            (20, 10),
        ),
        (
            RasterLimits {
                remaining_rgba_bytes: 201,
                ..LIMITS
            },
            (10, 5),
        ),
    ] {
        let image = renderer.rasterize_svg(RECT, limits, &control)?.into_rgba8();
        assert_eq!(image.dimensions(), expected);
        assert_eq!(
            image.get_pixel(expected.0 - 1, expected.1 - 1).0,
            [255, 85, 0, 255]
        );
    }
    Ok(())
}

#[test]
fn rejects_unusable_budgets_and_handles_large_natural_size() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    for limits in [
        RasterLimits {
            max_width: 0,
            ..LIMITS
        },
        RasterLimits {
            max_height: 0,
            ..LIMITS
        },
        RasterLimits {
            max_pixels: 0,
            ..LIMITS
        },
        RasterLimits {
            remaining_rgba_bytes: 3,
            ..LIMITS
        },
    ] {
        assert!(matches!(
            renderer.rasterize_svg(RECT, limits, &control),
            Err(ErrorKind::NoRasterBudget)
        ));
    }
    let empty = r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="1"/>"#;
    assert!(matches!(
        renderer.rasterize_svg(empty, LIMITS, &control),
        Err(ErrorKind::InvalidSvg(_))
    ));
    let huge =
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="4294967296" height="4294967296"/>"#;
    let image = renderer.rasterize_svg(
        huge,
        RasterLimits {
            remaining_rgba_bytes: 4,
            ..LIMITS
        },
        &control,
    )?;
    assert_eq!((image.width(), image.height()), (1, 1));
    Ok(())
}

#[test]
fn observes_cancellation_and_expired_deadline() -> Result<(), Box<dyn Error>> {
    let control = OperationControl::new();
    let renderer = MermanRenderer::new(&control)?;
    let cancelled = OperationControl::new();
    cancelled.clone().cancel();
    assert!(matches!(
        renderer.render_svg(FLOWCHART, &cancelled),
        Err(ErrorKind::Cancelled(error))
            if error.reason == CancelReason::Requested && error.phase == OperationPhase::Admission
    ));
    let expired = OperationControl::new().with_deadline(Duration::ZERO);
    assert!(matches!(
        renderer.render_svg(FLOWCHART, &expired),
        Err(ErrorKind::Cancelled(error)) if error.reason == CancelReason::DeadlineExceeded
    ));
    assert!(matches!(
        renderer.rasterize_svg(RECT, LIMITS, &cancelled.child()),
        Err(ErrorKind::Cancelled(error)) if error.phase == OperationPhase::Export
    ));
    Ok(())
}
