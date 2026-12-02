#[path = "../src/mermaid/merman.rs"]
mod adapter;

use std::time::Duration;

use adapter::{Control, TextFailure};

const FLOWCHART: &str = "flowchart TD\nA[開始] --> B[完了]";

#[test]
fn renders_japanese_fixture_as_plain_unicode_diagrams() {
    let cases: &[(&str, &[&str])] = &[
        ("flowchart", &["開始", "完了"]),
        ("sequence", &["利用者", "サーバー", "要求"]),
        ("ER", &["顧客", "注文", "購入"]),
        ("class", &["利用者", "注文"]),
    ];
    let sources: Vec<_> = include_str!("fixtures/mermaid-japanese.md")
        .split("```")
        .filter_map(|block| {
            let (info, source) = block.split_once('\n')?;
            (info.trim_end_matches('\r') == "mermaid").then_some(source)
        })
        .collect();
    assert_eq!(sources.len(), cases.len());
    let control = Control::new();
    for (source, (family, labels)) in sources.into_iter().zip(cases) {
        let diagram = control
            .text(source)
            .unwrap_or_else(|error| panic!("{family}: {error:?}"));
        assert!(diagram.rows.len() >= 3, "{family}");
        assert!(diagram.rows.iter().any(|row| row.contains('─')), "{family}");
        assert!(diagram.rows.iter().any(|row| row.contains('│')), "{family}");
        for label in *labels {
            assert!(
                diagram.rows.iter().any(|row| row.contains(label)),
                "{family} lost {label}: {:?}",
                diagram.rows
            );
        }
        assert!(
            diagram
                .rows
                .iter()
                .all(|row| !row.chars().any(char::is_control)),
            "{family}"
        );
        let cell_width = diagram
            .rows
            .iter()
            .map(|row| ratatui::text::Span::raw(row.as_str()).width())
            .max();
        assert_eq!(cell_width, Some(diagram.width), "{family}");
        assert!(
            diagram.rows.iter().any(|row| row.len() > diagram.width),
            "{family}"
        );
    }
}

#[test]
fn text_rejects_empty_malformed_unsupported_and_structured_only_sources() {
    let control = Control::new();
    for (source, expected) in [
        ("", TextFailure::NoDiagram),
        (" \r\n\t", TextFailure::NoDiagram),
        ("flowchart TD\nA[", TextFailure::InvalidDiagram),
        (
            "radar-beta\naxis A, B\ncurve one{1,2}\n",
            TextFailure::Unsupported,
        ),
        (
            "journey\n    title A trip\n    section Start\n      Walk: 5: Me\n",
            TextFailure::Unsupported,
        ),
    ] {
        assert_eq!(control.text(source), Err(expected), "{source:?}");
    }
}

#[test]
fn text_does_not_emit_terminal_controls_from_labels() {
    let source = "flowchart TD\nA[\"開始\u{1b}[31m\u{7}\u{9b}\"] --> B[\"完了\"]";
    match Control::new().text(source) {
        Ok(diagram) => {
            assert!(diagram.rows.iter().any(|row| row.contains("完了")));
            assert!(
                diagram
                    .rows
                    .iter()
                    .all(|row| !row.chars().any(char::is_control))
            );
        }
        Err(TextFailure::InvalidDiagram | TextFailure::UnsafeOutput) => {}
        Err(other) => panic!("unexpected failure: {other:?}"),
    }
}

#[test]
fn text_distinguishes_parent_cancellation_from_child_deadline() {
    let parent = Control::new();
    let child = parent.child(Duration::from_secs(10));
    parent.cancel();
    assert!(parent.is_cancelled());
    let expired = Control::new().child(Duration::ZERO);
    for source in [FLOWCHART, ""] {
        assert_eq!(child.text(source), Err(TextFailure::Cancelled));
        assert_eq!(expired.text(source), Err(TextFailure::DeadlineExceeded));
    }
}
