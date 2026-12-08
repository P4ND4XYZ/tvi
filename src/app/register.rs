pub(super) enum Register {
    Character(String),
    Line(String),
}

impl Register {
    pub(super) fn new(text: String, linewise: bool) -> Self {
        if linewise {
            Self::Line(text)
        } else {
            Self::Character(text)
        }
    }

    pub(super) fn text(&self) -> &str {
        match self {
            Self::Character(text) | Self::Line(text) => text,
        }
    }
}
