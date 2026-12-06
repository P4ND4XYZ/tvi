#[derive(Debug, PartialEq, Eq)]
pub(super) enum Command {
    Quit,
    ForceQuit,
    Write,
    Reload,
    Help,
    HideHighlights,
}

pub(super) fn parse(input: &str) -> Option<Command> {
    match input.trim() {
        "q" | "quit" => Some(Command::Quit),
        "q!" => Some(Command::ForceQuit),
        "w" => Some(Command::Write),
        "e!" => Some(Command::Reload),
        "help" => Some(Command::Help),
        "noh" | "nohlsearch" => Some(Command::HideHighlights),
        _ => None,
    }
}

pub(crate) fn is_builtin_command(name: &str) -> bool {
    parse(name).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_command_aliases() {
        for (input, expected) in [
            ("q", Command::Quit),
            ("quit", Command::Quit),
            ("q!", Command::ForceQuit),
            ("w", Command::Write),
            ("e!", Command::Reload),
            ("help", Command::Help),
            ("noh", Command::HideHighlights),
            ("nohlsearch", Command::HideHighlights),
        ] {
            assert_eq!(parse(input), Some(expected));
        }
        assert_eq!(parse("qa"), None);
    }
}
