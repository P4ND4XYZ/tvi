use arboard::{Clipboard, Error};

pub(super) trait ClipboardWriter {
    fn write_text(&mut self, text: &str) -> Result<(), String>;
}

#[derive(Default)]
pub(super) struct SystemClipboard {
    // Keep the selection owner alive on platforms such as X11.
    handle: Option<Clipboard>,
}

impl ClipboardWriter for SystemClipboard {
    fn write_text(&mut self, text: &str) -> Result<(), String> {
        let handle = match &mut self.handle {
            Some(handle) => handle,
            None => self.handle.insert(Clipboard::new().map_err(|error| {
                message(
                    &error,
                    "クリップボードを開けません。デスクトップ環境を確認してください",
                )
            })?),
        };
        handle.set_text(text).map_err(|error| {
            message(
                &error,
                "クリップボードに書き込めません。もう一度試してください",
            )
        })
    }
}

fn message(error: &Error, fallback: &str) -> String {
    match error {
        Error::ClipboardOccupied => "クリップボードは使用中です。もう一度試してください",
        Error::ClipboardNotSupported => "この環境ではクリップボードを利用できません",
        Error::ConversionFailure => "選択した文字をクリップボード用に変換できません",
        _ => fallback,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_contention_without_exposing_backend_details() {
        assert_eq!(
            message(&Error::ClipboardOccupied, "失敗"),
            "クリップボードは使用中です。もう一度試してください"
        );
        let error = Error::Unknown {
            description: "backend detail\nextra line".into(),
        };
        assert_eq!(message(&error, "書き込み失敗"), "書き込み失敗");
    }
}
